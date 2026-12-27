//! Reparto entre hilos del sistema.
//!
//! Dibujar una página reparte trabajo varias veces seguidas (descomprimir, interpretar, pintar), y
//! pasar páginas seguidas repite ese ciclo en cada una. Crear y acabar hilos en cada reparto o en
//! cada página cuesta más que dibujar una página ligera.
//!
//! [`Hilos`] mantiene un equipo persistente de obreros con arranque perezoso: no crea ningún hilo
//! hasta el primer reparto real (`n >= 2` con `hilos >= 2`) y solo lanza los necesarios mientras
//! queda trabajo pendiente. Al soltar [`Hilos`], todos los obreros paran y se unen limpiamente.

// El trabajo que se reparte vive en la pila de quien lo reparte, y los hilos lo reciben por un puntero sin
// tiempo de vida. Es lo único inseguro del módulo: véase `Hilos::repartir`.
#![allow(unsafe_code)]

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError};
use std::thread::JoinHandle;

use sintaxis::{Ejecutor, Secuencial};

/// Vueltas que un hilo sin trabajo espera despierto antes de dormirse: ~50–100 µs.
const VUELTAS: usize = 3000;

#[derive(Clone, Copy)]
struct Trabajo {
    f: *const (dyn Fn(usize) + Sync),
    n: usize,
    /// Obreros que pueden hacer falta para este trabajo (`<= Hilos::n - 1`).
    necesarios: usize,
}

// SAFETY: lo apuntado es `Sync` y sigue vivo mientras alguien lo pueda usar (véase `Hilos::repartir`).
unsafe impl Send for Trabajo {}

#[derive(Default)]
struct Estado {
    trabajo: Option<Trabajo>,
    /// Hilos que tienen el trabajo entre manos.
    dentro: usize,
    /// Obreros dormidos en `hay`: si es 0 no hace falta tocar el `Condvar`.
    dormidos: usize,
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
    /// Obreros vivos o con el cupo reservado durante su creación.
    lanzados: AtomicUsize,
    /// Hilos del equipo; vive aquí para que los propios obreros puedan escalar el equipo en árbol.
    obreros: Mutex<Vec<JoinHandle<()>>>,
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

    /// Crea hasta `tope_lote` obreros nuevos si aún faltan hasta `necesarios` y quedan al menos dos tareas
    /// sin reclamar en `n` (una para el hilo actual y otra para el nuevo obrero). Reserva primero el cupo
    /// en `lanzados` para no mantener bloqueado `obreros` durante la llamada al SO.
    fn crecer(self: &Arc<Self>, tope_lote: usize, necesarios: usize, n: usize) {
        if self.lanzados.load(Ordering::Acquire) >= necesarios {
            return;
        }
        for _ in 0..tope_lote {
            if self.siguiente.load(Ordering::Relaxed).saturating_add(1) >= n {
                break;
            }
            if self
                .lanzados
                .try_update(Ordering::AcqRel, Ordering::Acquire, |actual| {
                    (actual < necesarios).then_some(actual + 1)
                })
                .is_err()
            {
                break;
            }
            let eq = Arc::clone(self);
            match std::thread::Builder::new().spawn(move || eq.esperar()) {
                Ok(h) => abrir(&self.obreros).push(h),
                Err(_) => {
                    self.lanzados.fetch_sub(1, Ordering::AcqRel);
                    break;
                }
            }
        }
    }

    /// Lo que hace cada hilo obrero hasta que el equipo se cierra al soltar [`Hilos`].
    fn esperar(self: Arc<Self>) {
        let mut vista = 0;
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
                        if let Some(t) = e.trabajo
                            && self.siguiente.load(Ordering::Relaxed) < t.n
                        {
                            e.dentro += 1;
                            break t;
                        }
                    }
                    e.dormidos += 1;
                    e = self.hay.wait(e).unwrap_or_else(|e| e.into_inner());
                    e.dormidos -= 1;
                }
            };
            // SAFETY: este hilo está apuntado en `dentro`: quien reparte no vuelve hasta que se borre.
            let f = unsafe { &*t.f };
            let r = catch_unwind(AssertUnwindSafe(|| {
                self.crecer(3, t.necesarios, t.n);
                self.hacer(f, t.n)
            }));
            let mut e = abrir(&self.estado);
            if let Err(p) = r {
                // Que nadie empiece más tareas de este trabajo.
                self.siguiente.store(usize::MAX / 2, Ordering::Relaxed);
                if e.panico.is_none() {
                    e.panico = Some(p);
                } else {
                    // Un destructor que vuelva a entrar en pánico impediría descontar a este obrero.
                    std::mem::forget(p);
                }
            }
            e.dentro -= 1;
            if e.dentro == 0 {
                self.libre.notify_all();
            }
        }
    }
}

/// Reparte las tareas entre un equipo persistente de hilos con arranque perezoso: todos los obreros
/// terminan antes de que [`Hilos`] se destruya, y cada llamada a [`Ejecutor::para_cada`] termina
/// todas las tareas antes de volver.
pub struct Hilos {
    n: usize,
    equipo: Arc<Equipo>,
}

impl Hilos {
    pub fn new(n: usize) -> Self {
        Hilos {
            n: n.max(1),
            equipo: Arc::new(Equipo::default()),
        }
    }

    /// Tantos hilos como núcleos tenga la máquina.
    pub fn todos() -> Self {
        Self::new(std::thread::available_parallelism().map_or(1, |n| n.get()))
    }

    /// `false` si otro hilo (o un reparto exterior) ya está repartiendo en el equipo.
    fn repartir(&self, n: usize, necesarios: usize, f: &(dyn Fn(usize) + Sync)) -> bool {
        let turno = match self.equipo.turno.try_lock() {
            Ok(t) => t,
            Err(TryLockError::Poisoned(t)) => t.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        // SAFETY: solo se alarga el tiempo de vida. Un hilo toma el puntero con `estado` cerrado y a la vez se
        // apunta en `dentro`; aquí, antes de volver (también si `f` entra en pánico), se retira el trabajo y se
        // espera a que `dentro` sea 0. Después nadie tiene el puntero.
        let largo: &'static (dyn Fn(usize) + Sync) =
            unsafe { std::mem::transmute::<&(dyn Fn(usize) + Sync), &'static (dyn Fn(usize) + Sync)>(f) };
        let dormidos = {
            let mut e = abrir(&self.equipo.estado);
            self.equipo.siguiente.store(0, Ordering::Relaxed);
            e.trabajo = Some(Trabajo { f: largo, n, necesarios });
            self.equipo.vez.fetch_add(1, Ordering::Release);
            e.dormidos
        };
        if dormidos > 0 {
            if necesarios >= dormidos {
                self.equipo.hay.notify_all();
            } else {
                for _ in 0..necesarios {
                    self.equipo.hay.notify_one();
                }
            }
        }
        // Lanza solo un primer lote pequeño para que el hilo principal empiece a trabajar enseguida;
        // los obreros escalarán el equipo en árbol si todavía queda trabajo pendiente.
        let mio = catch_unwind(AssertUnwindSafe(|| {
            self.equipo.crecer(2, necesarios, n);
            self.equipo.hacer(f, n)
        }));
        if mio.is_err() {
            // Que los obreros no empiecen más tareas si el hilo principal ha entrado en pánico.
            self.equipo.siguiente.store(usize::MAX / 2, Ordering::Relaxed);
        }
        let mut e = abrir(&self.equipo.estado);
        e.trabajo = None;
        while e.dentro > 0 {
            e = self.equipo.libre.wait(e).unwrap_or_else(|e| e.into_inner());
        }
        let suyo = e.panico.take();
        drop(e);
        drop(turno);
        if let Err(p) = mio {
            resume_unwind(p);
        }
        if let Some(p) = suyo {
            resume_unwind(p);
        }
        true
    }

    #[cfg(test)]
    fn lanzados(&self) -> usize {
        self.equipo.lanzados.load(Ordering::Acquire)
    }
}

impl Drop for Hilos {
    fn drop(&mut self) {
        let obreros = std::mem::take(&mut *abrir(&self.equipo.obreros));
        if obreros.is_empty() {
            return;
        }
        {
            let mut e = abrir(&self.equipo.estado);
            e.acabar = true;
            self.equipo.vez.fetch_add(1, Ordering::Release);
        }
        self.equipo.hay.notify_all();
        for h in obreros {
            let _ = h.join();
        }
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
        // Un reparto dentro de otro (o varias páginas a la vez sobre el mismo ejecutor)
        // no puede usar el equipo, que está ocupado: crea un grupo puntual.
        if self.repartir(n, hilos - 1, f) {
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
                if std::thread::Builder::new().spawn_scoped(s, correr).is_err() {
                    break;
                }
            }
            correr();
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn suma(h: &Hilos, n: usize) -> usize {
        let s = AtomicUsize::new(0);
        h.para_cada(n, &|i| _ = s.fetch_add(i + 1, Ordering::Relaxed));
        s.into_inner()
    }

    #[test]
    fn arranque_perezoso_sin_hilos_en_vacio_o_uno() {
        let h = Hilos::new(8);
        assert_eq!(h.lanzados(), 0);
        h.con_equipo(&mut || {
            assert_eq!(suma(&h, 0), 0);
            assert_eq!(suma(&h, 1), 1);
        });
        assert_eq!(h.lanzados(), 0);
        assert_eq!(suma(&h, 4), 10);
        assert!(h.lanzados() <= 3);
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
    fn el_equipo_crece_si_hacen_falta_todos() {
        let h = Hilos::new(24);
        assert_eq!(h.lanzados(), 0);
        h.con_equipo(&mut || {
            // Todas las tareas a la vez: hacen falta tantos hilos como tareas.
            let dentro = AtomicUsize::new(0);
            h.para_cada(24, &|_| {
                dentro.fetch_add(1, Ordering::SeqCst);
                let antes = Instant::now();
                while dentro.load(Ordering::SeqCst) < 24 {
                    assert!(antes.elapsed() < Duration::from_secs(20), "faltan hilos");
                    std::thread::yield_now();
                }
            });
            assert_eq!(h.lanzados(), 23);
            assert_eq!(suma(&h, 100), 5050);
        });
        // El equipo persiste vivo hasta que se suelta `Hilos`.
        assert_eq!(h.lanzados(), 23);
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
