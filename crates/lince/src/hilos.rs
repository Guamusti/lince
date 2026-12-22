//! Reparto entre hilos del sistema.
//!
//! Dibujar una página reparte trabajo varias veces seguidas (descomprimir, interpretar, pintar), y crear y
//! acabar los hilos cada vez cuesta más que dibujar una página normal. Mientras dura
//! [`Ejecutor::con_equipo`] hay un equipo de hilos esperando trabajo; al acabar, todos han terminado.
//!
//! El equipo empieza siendo pequeño y crece si un reparto se alarga: en una página ligera, crear veinte hilos
//! cuesta más que lo que ahorran, y además frenan a quien la está interpretando.

// El trabajo que se reparte vive en la pila de quien lo reparte, y los hilos lo reciben por un puntero sin
// tiempo de vida. Es lo único inseguro del módulo: véase `Equipo::repartir`.
#![allow(unsafe_code)]

use std::any::Any;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, TryLockError};
use std::thread::Scope;
use std::time::{Duration, Instant};

use sintaxis::{Ejecutor, Secuencial};

/// Vueltas que un hilo sin trabajo espera despierto antes de dormirse: unas decenas de microsegundos.
const VUELTAS: usize = 4000;
/// Hilos con los que empieza el equipo, además del que reparte.
const DE_ENTRADA: usize = 7;
/// Si un reparto lleva este tiempo y aún quedan tareas, el equipo se completa: varias veces lo que cuesta crear
/// un hilo.
const PACIENCIA: Duration = Duration::from_micros(2000);

#[derive(Clone, Copy)]
struct Trabajo {
    f: *const (dyn Fn(usize) + Sync),
    n: usize,
}

// SAFETY: lo apuntado es `Sync` y sigue vivo mientras alguien lo pueda usar (véase `Equipo::repartir`).
unsafe impl Send for Trabajo {}

#[derive(Default)]
struct Estado {
    trabajo: Option<Trabajo>,
    /// Hilos que tienen el trabajo entre manos.
    dentro: usize,
    acabar: bool,
    panico: Option<Box<dyn Any + Send>>,
}

#[derive(Default)]
struct Equipo {
    estado: Mutex<Estado>,
    /// Cambia con cada trabajo y al acabar: lo miran los que esperan despiertos.
    vez: AtomicUsize,
    hay: Condvar,
    libre: Condvar,
    siguiente: AtomicUsize,
    /// Si hay hilos esperando trabajo.
    activo: AtomicBool,
    /// Lo tiene quien reparte: los demás se buscan otros hilos.
    turno: Mutex<()>,
}

fn abrir<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Equipo {
    fn hacer(&self, f: &(dyn Fn(usize) + Sync), n: usize) {
        loop {
            let i = self.siguiente.fetch_add(1, Ordering::Relaxed);
            if i >= n {
                break;
            }
            f(i);
        }
    }

    /// Mientras el equipo está a medias, el primer hilo no trabaja: vigila cada reparto y, si se alarga, crea
    /// los hilos que faltan. No puede ser uno de los que trabajan, porque una sola tarea puede durar mucho.
    fn vigilar(&self, n: usize) -> bool {
        let antes = Instant::now();
        while self.siguiente.load(Ordering::Relaxed) < n {
            if antes.elapsed() >= PACIENCIA {
                return true;
            }
            for _ in 0..50 {
                std::hint::spin_loop();
            }
        }
        false
    }

    /// `false` si otro está repartiendo.
    fn repartir(&self, n: usize, f: &(dyn Fn(usize) + Sync)) -> bool {
        let _turno = match self.turno.try_lock() {
            Ok(t) => t,
            Err(TryLockError::Poisoned(t)) => t.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        // SAFETY: solo se alarga el tiempo de vida. Un hilo toma el puntero con `estado` cerrado y a la vez se
        // apunta en `dentro`; aquí, antes de volver (también si `f` entra en pánico), se retira el trabajo y se
        // espera a que `dentro` sea 0. Después nadie tiene el puntero.
        let largo: &'static (dyn Fn(usize) + Sync) =
            unsafe { std::mem::transmute::<&(dyn Fn(usize) + Sync), &'static (dyn Fn(usize) + Sync)>(f) };
        {
            let mut e = abrir(&self.estado);
            self.siguiente.store(0, Ordering::Relaxed);
            e.trabajo = Some(Trabajo { f: largo, n });
            self.vez.fetch_add(1, Ordering::Release);
        }
        self.hay.notify_all();
        let mio = catch_unwind(AssertUnwindSafe(|| self.hacer(f, n)));
        let mut e = abrir(&self.estado);
        e.trabajo = None;
        while e.dentro > 0 {
            e = self.libre.wait(e).unwrap_or_else(|e| e.into_inner());
        }
        let suyo = e.panico.take();
        drop(e);
        if let Err(p) = mio {
            resume_unwind(p);
        }
        if let Some(p) = suyo {
            resume_unwind(p);
        }
        true
    }

    /// Lo que hace cada hilo del equipo hasta que se acaba.
    fn esperar<'s>(&'s self, s: &'s Scope<'s, '_>, k: usize, n: usize) {
        let mut vista = 0;
        let mut vigia = k == 0 && n > DE_ENTRADA;
        loop {
            for _ in 0..VUELTAS {
                if self.vez.load(Ordering::Acquire) != vista {
                    break;
                }
                std::hint::spin_loop();
            }
            let t = {
                let mut e = abrir(&self.estado);
                loop {
                    if e.acabar {
                        return;
                    }
                    let vez = self.vez.load(Ordering::Acquire);
                    if vez != vista {
                        vista = vez;
                        if let Some(t) = e.trabajo {
                            e.dentro += 1;
                            break t;
                        }
                    }
                    e = self.hay.wait(e).unwrap_or_else(|e| e.into_inner());
                }
            };
            // SAFETY: este hilo está apuntado en `dentro`: quien reparte no vuelve hasta que se borre.
            let f = unsafe { &*t.f };
            if vigia && self.vigilar(t.n) {
                vigia = false;
                self.alistar(s, DE_ENTRADA, DE_ENTRADA..n, n);
            }
            let r = catch_unwind(AssertUnwindSafe(|| self.hacer(f, t.n)));
            let mut e = abrir(&self.estado);
            if let Err(p) = r {
                // Que nadie empiece más tareas de este trabajo.
                self.siguiente.store(usize::MAX / 2, Ordering::Relaxed);
                e.panico.get_or_insert(p);
            }
            e.dentro -= 1;
            if e.dentro == 0 {
                self.libre.notify_all();
            }
        }
    }

    /// El hilo `k` de los de `r` y los que cuelgan de él: cada uno crea otros dos, para no crearlos
    /// todos en fila.
    fn alistar<'s>(&'s self, s: &'s Scope<'s, '_>, k: usize, r: Range<usize>, n: usize) {
        s.spawn(move || {
            let h = 2 * k + 1 - r.start;
            (h..r.end).take(2).for_each(|h| self.alistar(s, h, r.clone(), n));
            self.esperar(s, k, n);
        });
    }
}

/// Reparte las tareas entre hilos: todos terminan antes de volver o, dentro de [`Ejecutor::con_equipo`], al acabar.
pub struct Hilos {
    n: usize,
    equipo: Equipo,
}

impl Hilos {
    pub fn new(n: usize) -> Self {
        Hilos { n: n.max(1), equipo: Equipo::default() }
    }

    /// Tantos hilos como núcleos tenga la máquina.
    pub fn todos() -> Self {
        Self::new(std::thread::available_parallelism().map_or(1, |n| n.get()))
    }
}

impl Ejecutor for Hilos {
    fn hilos(&self) -> usize {
        self.n
    }

    fn para_cada(&self, n: usize, f: &(dyn Fn(usize) + Sync)) {
        let hilos = self.n.min(n);
        if hilos <= 1 {
            return Secuencial.para_cada(n, f);
        }
        // Un reparto dentro de otro no cuenta con el equipo, que está ocupado: crea sus hilos.
        if self.equipo.activo.load(Ordering::Acquire) && self.equipo.repartir(n, f) {
            return;
        }
        let siguiente = AtomicUsize::new(0);
        let correr = || {
            loop {
                let i = siguiente.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    break;
                }
                f(i);
            }
        };
        std::thread::scope(|s| {
            for _ in 1..hilos {
                s.spawn(correr);
            }
            correr();
        });
    }

    fn con_equipo(&self, f: &mut dyn FnMut()) {
        let q = &self.equipo;
        if self.n <= 1 || q.activo.swap(true, Ordering::AcqRel) {
            return f();
        }
        abrir(&q.estado).acabar = false;
        let r = std::thread::scope(|s| {
            let n = self.n - 1;
            q.alistar(s, 0, 0..n.min(DE_ENTRADA), n);
            let r = catch_unwind(AssertUnwindSafe(&mut *f));
            q.activo.store(false, Ordering::Release);
            // Quien aún reparta (otra página a la vez) acaba lo suyo: los hilos solo salen entre trabajos.
            abrir(&q.estado).acabar = true;
            q.vez.fetch_add(1, Ordering::Release);
            q.hay.notify_all();
            r
        });
        if let Err(p) = r {
            resume_unwind(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suma(h: &Hilos, n: usize) -> usize {
        let s = AtomicUsize::new(0);
        h.para_cada(n, &|i| _ = s.fetch_add(i + 1, Ordering::Relaxed));
        s.into_inner()
    }

    #[test]
    fn el_equipo_hace_cada_tarea_una_vez() {
        for hilos in [1, 2, 3, 8, 40] {
            let h = Hilos::new(hilos);
            for _ in 0..20 {
                h.con_equipo(&mut || {
                    for n in [0, 1, 2, 7, 100, 3000] {
                        assert_eq!(suma(&h, n), n * (n + 1) / 2);
                    }
                    // Un reparto dentro de otro, y un equipo dentro de otro.
                    let s = AtomicUsize::new(0);
                    h.para_cada(10, &|_| _ = s.fetch_add(suma(&h, 10), Ordering::Relaxed));
                    assert_eq!(s.into_inner(), 550);
                    h.con_equipo(&mut || assert_eq!(suma(&h, 50), 1275));
                });
                assert_eq!(suma(&h, 50), 1275);
            }
        }
    }

    #[test]
    fn el_equipo_crece_si_un_reparto_se_alarga() {
        let h = Hilos::new(24);
        h.con_equipo(&mut || {
            // Todas las tareas a la vez: hacen falta tantos hilos como tareas, y al principio no los hay.
            let dentro = AtomicUsize::new(0);
            h.para_cada(24, &|_| {
                dentro.fetch_add(1, Ordering::SeqCst);
                let antes = Instant::now();
                while dentro.load(Ordering::SeqCst) < 24 {
                    assert!(antes.elapsed() < Duration::from_secs(20), "faltan hilos");
                    std::thread::yield_now();
                }
            });
            assert_eq!(suma(&h, 100), 5050);
        });
    }

    #[test]
    fn varias_paginas_a_la_vez() {
        let h = Hilos::new(6);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..200 {
                        h.con_equipo(&mut || assert_eq!(suma(&h, 64), 2080));
                    }
                });
            }
        });
    }

    #[test]
    fn un_panico_llega_a_quien_reparte() {
        let h = Hilos::new(4);
        for malo in [0, 5, 99] {
            let r = catch_unwind(AssertUnwindSafe(|| {
                h.con_equipo(&mut || h.para_cada(100, &|i| assert!(i != malo, "a propósito")));
            }));
            assert!(r.is_err());
            h.con_equipo(&mut || assert_eq!(suma(&h, 100), 5050));
        }
    }
}
