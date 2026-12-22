//! La máquina de registros: cada registro es una tira de puntos y cada instrucción, un bucle corto que
//! el compilador vectoriza (AVX2, NEON o lo que haya).

use std::collections::HashMap;
use std::ops::{Add, Mul, Neg, Sub};

use crate::num::{Op, escalar};
use crate::ssa::{Id, NADIE};

/// Registros a la vez, y valores entre tramos.
pub const TOPE_REGS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cod {
    RR(Op),
    /// Con la constante a la derecha y a la izquierda.
    RK(Op),
    KR(Op),
    Cte,
    Elegir,
    Mod {
        laxo: bool,
    },
    /// (a·b + c + k) mod p.
    MulSumaMod {
        laxo: bool,
    },
}

/// Una instrucción antes de repartir registros.
#[derive(Debug, Clone, Copy)]
pub struct Abstracta {
    pub cod: Cod,
    pub d: Id,
    pub o: [Id; 3],
    pub k: f64,
    pub p: f64,
}

#[derive(Debug, Clone, Copy)]
struct Ins {
    cod: Cod,
    d: u16,
    o: [u16; 3],
    k: f64,
    p: f64,
    inv: f64,
}

#[derive(Debug, Clone, Copy)]
struct Ins32 {
    cod: Cod,
    d: u16,
    o: [u16; 3],
    k: f32,
    p: f32,
    inv: f32,
}

/// Una lista de instrucciones con sus registros.
pub struct Codigo {
    ins: Vec<Ins>,
    regs: usize,
}

/// Una cadena de rondas `(x, y) ↦ (y, (y² + x + k) mod p)` donde los registros intermedios no se
/// vuelven a leer fuera de la cadena: `x` e `y` se quedan en registros de la CPU toda la cadena.
struct Racha {
    x: u16,
    y: u16,
    dx: u16,
    dy: u16,
    p: f32,
    inv: f32,
    ks: Vec<f32>,
}

enum Paso32 {
    Bloque(Vec<Ins32>),
    Racha(Racha),
}

/// Versión compacta en f32 (enteros exactos < 2^24) con `1/p` precalculado.
pub struct Codigo32 {
    pasos: Vec<Paso32>,
    n_ins: usize,
    regs: usize,
}

/// Asignación de registros. El destino nunca coincide con un operando.
#[derive(Default)]
pub struct Reparto {
    pub de: HashMap<Id, u16>,
    libres: Vec<u16>,
    n: usize,
    fijos: usize,
}

impl Reparto {
    /// Un registro para un valor que ya viene dado y que no se suelta nunca.
    pub fn fijar(&mut self, v: Id) -> u16 {
        let r = self.n as u16;
        self.n += 1;
        self.fijos = self.n;
        self.de.insert(v, r);
        r
    }

    /// `dejar`: valores que han de seguir en su registro al final.
    pub fn repartir(&mut self, ins: &[Abstracta], dejar: &[Id]) -> Option<Codigo> {
        let mut ultimo: HashMap<Id, usize> = HashMap::with_capacity(ins.len());
        for (k, i) in ins.iter().enumerate() {
            for o in i.o.iter().chain([&i.d]) {
                ultimo.insert(*o, k);
            }
        }
        for d in dejar {
            ultimo.insert(*d, usize::MAX);
        }
        let mut v = Vec::with_capacity(ins.len());
        for (k, i) in ins.iter().enumerate() {
            let o = i.o.map(|o| if o == NADIE { 0 } else { self.de[&o] });
            // Una constante puede estar ya puesta de antes.
            let d = self.de.get(&i.d).copied().or_else(|| self.libres.pop()).unwrap_or_else(|| {
                self.n += 1;
                (self.n - 1) as u16
            });
            if self.n > TOPE_REGS {
                return None;
            }
            self.de.insert(i.d, d);
            let inv = if i.p != 0.0 { 1.0 / i.p } else { 0.0 };
            v.push(Ins { cod: i.cod, d, o, k: i.k, p: i.p, inv });
            for o in i.o.iter().chain([&i.d]) {
                if *o != NADIE
                    && ultimo[o] == k
                    && let Some(&r) = self.de.get(o)
                    && r as usize >= self.fijos
                {
                    self.de.remove(o);
                    self.libres.push(r);
                }
            }
        }
        Some(Codigo { ins: v, regs: self.n })
    }
}

/// Lo que comparten f32 y f64.
pub trait Real:
    Copy + Default + PartialOrd + Add<Output = Self> + Sub<Output = Self> + Mul<Output = Self> + Neg<Output = Self>
{
    const UNO: Self;
    const REDONDEO: Self;
    fn de(x: f64) -> Self;
    fn a(self) -> f64;
    /// self·b + c. Solo donde da igual que haya un redondeo o dos.
    fn mula(self, b: Self, c: Self) -> Self;
}

macro_rules! real {
    ($t:ty, $magia:expr) => {
        impl Real for $t {
            const UNO: Self = 1.0;
            const REDONDEO: Self = $magia;
            #[inline(always)]
            fn de(x: f64) -> Self {
                x as $t
            }
            #[inline(always)]
            fn a(self) -> f64 {
                self as f64
            }
            #[inline(always)]
            fn mula(self, b: Self, c: Self) -> Self {
                if cfg!(any(target_feature = "fma", target_arch = "aarch64")) { self.mul_add(b, c) } else { self * b + c }
            }
        }
    };
}
// 1,5·2^23 y 1,5·2^52: al sumarla, el valor queda redondeado al entero.
real!(f32, 12_582_912.0);
real!(f64, 6_755_399_441_055_744.0);

/// Los registros se recorren por bloques enteros: el último se calcula aunque sobren puntos, que no lee nadie.
pub const BLOQUE: usize = 16;

// Cada bucle va en su propia función, con tiras de la misma longitud: dentro de `correr`, que es enorme, el
// compilador no siempre los vectoriza.
#[inline(never)]
fn dos<T: Real>(d: &mut [T], a: &[T], b: &[T], f: impl Fn(T, T) -> T) {
    let n = d.len() / BLOQUE * BLOQUE;
    let (d, a, b) = (&mut d[..n], &a[..n], &b[..n]);
    for i in 0..n {
        d[i] = f(a[i], b[i]);
    }
}

#[inline(never)]
fn una<T: Real>(d: &mut [T], a: &[T], f: impl Fn(T) -> T) {
    let n = d.len() / BLOQUE * BLOQUE;
    let (d, a) = (&mut d[..n], &a[..n]);
    for i in 0..n {
        d[i] = f(a[i]);
    }
}

#[inline(never)]
fn tres<T: Real>(d: &mut [T], [a, b, c]: [&[T]; 3], f: impl Fn(T, T, T) -> T) {
    let n = d.len() / BLOQUE * BLOQUE;
    let (d, a, b, c) = (&mut d[..n], &a[..n], &b[..n], &c[..n]);
    for i in 0..n {
        d[i] = f(a[i], b[i], c[i]);
    }
}

/// v menos el múltiplo de p más cercano, con todo entero y exacto: el resultado es congruente con v y no
/// pasa de p/2 (y un pelo, por el redondeo del cociente).
#[inline(always)]
fn resto_de<T: Real>(p: T, inv: T) -> impl Fn(T) -> T {
    move |v| {
        let q = v.mula(inv, T::REDONDEO) - T::REDONDEO;
        (-q).mula(p, v)
    }
}

#[inline(always)]
fn normal<T: Real>(r: T, p: T) -> T {
    if r < T::default() { r + p } else { r }
}

impl Codigo {
    pub fn resumen(&self) -> String {
        format!("{} instrucciones, {} registros", self.ins.len(), self.regs)
    }

    pub fn registros<T: Real>(&self, ancho: usize) -> Vec<Vec<T>> {
        vec![vec![T::default(); ancho.next_multiple_of(BLOQUE)]; self.regs]
    }

    /// Convierte a `Codigo32`, fusionando rachas de recurrencias cuadráticas modulares con el mismo
    /// módulo cuyos registros intermedios no sigan vivos al salir de la racha.
    pub fn a_f32(&self, vivos_al_final: &[u16]) -> Codigo32 {
        let ins: Vec<Ins32> = self
            .ins
            .iter()
            .map(|i| Ins32 { cod: i.cod, d: i.d, o: i.o, k: i.k as f32, p: i.p as f32, inv: i.inv as f32 })
            .collect();
        let n_ops = |cod: Cod| match cod {
            Cod::Cte => 0,
            Cod::RK(_) | Cod::KR(_) | Cod::Mod { .. } => 1,
            Cod::RR(_) => 2,
            Cod::Elegir | Cod::MulSumaMod { .. } => 3,
        };
        let mut pasos = Vec::new();
        let mut sueltas = Vec::new();
        let mut i = 0;
        while i < ins.len() {
            if matches!(ins[i].cod, Cod::MulSumaMod { laxo: true }) && ins[i].o[0] == ins[i].o[1] {
                let p = ins[i].p;
                let inv = ins[i].inv;
                let (x0, y0) = (ins[i].o[2], ins[i].o[0]);
                let (mut x, mut y) = (x0, y0);
                let mut j = i;
                while j < ins.len() {
                    let s = &ins[j];
                    if matches!(s.cod, Cod::MulSumaMod { laxo: true })
                        && s.p == p
                        && s.o[0] == y
                        && s.o[1] == y
                        && s.o[2] == x
                    {
                        x = y;
                        y = s.d;
                        j += 1;
                    } else {
                        break;
                    }
                }
                if j - i >= 8 {
                    let (dx, dy) = (x, y);
                    // Registros realmente vivos en el punto `j` (análisis hacia atrás desde el final).
                    let mut vivo = vec![false; self.regs];
                    for &r in vivos_al_final {
                        if (r as usize) < self.regs {
                            vivo[r as usize] = true;
                        }
                    }
                    for s in ins[j..].iter().rev() {
                        vivo[s.d as usize] = false;
                        for &o in &s.o[..n_ops(s.cod)] {
                            if (o as usize) < self.regs {
                                vivo[o as usize] = true;
                            }
                        }
                    }
                    let segura = ins[i..j].iter().all(|s| s.d == dx || s.d == dy || !vivo[s.d as usize]);
                    if segura {
                        if !sueltas.is_empty() {
                            pasos.push(Paso32::Bloque(std::mem::take(&mut sueltas)));
                        }
                        let ks = ins[i..j].iter().map(|s| s.k).collect();
                        pasos.push(Paso32::Racha(Racha { x: x0, y: y0, dx, dy, p, inv, ks }));
                    } else {
                        sueltas.extend_from_slice(&ins[i..j]);
                    }
                    i = j;
                    continue;
                }
            }
            sueltas.push(ins[i]);
            i += 1;
        }
        if !sueltas.is_empty() {
            pasos.push(Paso32::Bloque(sueltas));
        }
        Codigo32 { pasos, n_ins: ins.len(), regs: self.regs }
    }

    /// Ejecuta todo sobre los `n` primeros puntos de cada registro.
    pub fn correr<T: Real>(&self, regs: &mut [Vec<T>], n: usize) {
        let n = n.next_multiple_of(BLOQUE);
        let bit = |v: bool| if v { T::UNO } else { T::default() };
        for i in &self.ins {
            let mut dst = std::mem::take(&mut regs[i.d as usize]);
            let d = &mut dst[..n];
            let (k, p, inv) = (T::de(i.k), T::de(i.p), T::de(i.inv));
            let r = |j: usize| &regs[i.o[j] as usize][..n];
            // Cada operación, con sus tres formas de operandos.
            macro_rules! op {
                ($f:expr) => {{
                    let f = $f;
                    match i.cod {
                        Cod::RR(_) => dos(d, r(0), r(1), f),
                        Cod::RK(_) => una(d, r(0), |a| f(a, k)),
                        _ => una(d, r(0), |b| f(k, b)),
                    }
                }};
            }
            macro_rules! todas {
                ($op:expr, $($v:ident),*) => {
                    match $op {
                        $(Op::$v => op!(|a: T, b: T| T::de(escalar(Op::$v, a.a(), b.a()))),)*
                        Op::Suma => op!(|a: T, b: T| a + b),
                        Op::Resta => op!(|a: T, b: T| a - b),
                        Op::Mul => op!(|a: T, b: T| a * b),
                        Op::Neg => op!(|a: T, _: T| -a),
                        Op::Igual => op!(|a: T, b: T| bit(a == b)),
                        Op::Distinto => op!(|a: T, b: T| bit(a != b)),
                        Op::Menor => op!(|a: T, b: T| bit(a < b)),
                        Op::MenorIgual => op!(|a: T, b: T| bit(a <= b)),
                        Op::Elegir => {}
                    }
                };
            }
            match i.cod {
                Cod::RR(o) | Cod::RK(o) | Cod::KR(o) => todas!(
                    o, Div, DivEnt, Mod, Abs, Techo, Suelo, Redondeo, Truncar, Raiz, Seno, Coseno, Atan, Exp, Ln, Log, Y, O,
                    Xor, No, YBits, OBits, XorBits, NoBits, Desplazar
                ),
                Cod::Cte => d.fill(k),
                Cod::Elegir => tres(d, [r(0), r(1), r(2)], |a, b, c| if c != T::default() { a } else { b }),
                Cod::Mod { laxo } => {
                    let f = resto_de(p, inv);
                    if laxo { una(d, r(0), f) } else { una(d, r(0), |v| normal(f(v), p)) }
                }
                Cod::MulSumaMod { laxo } => {
                    let f = resto_de(p, inv);
                    let e = [r(0), r(1), r(2)];
                    if laxo {
                        tres(d, e, |a, b, c| f(a.mula(b, c) + k))
                    } else {
                        tres(d, e, |a, b, c| normal(f(a.mula(b, c) + k), p))
                    }
                }
            }
            regs[i.d as usize] = dst;
        }
    }
}

/// Puntos por pase en `Codigo32`: 1024 f32 = 4 KB por registro (cabe en L1 con pocos registros y amortiza el despacho).
const TIRA32: usize = 1024;
/// Instrucciones por bloque: 1024 × 24 B = 24 KB, cabe en L1 mientras recorre todos los lotes de la banda.
const BLOQUE_INS: usize = 1024;

#[inline(never)]
fn msm_laxo(d: &mut [f32], a: &[f32], b: &[f32], c: &[f32], k: f32, p: f32, inv: f32) {
    let n = d.len() / BLOQUE * BLOQUE;
    let (d, a, b, c) = (&mut d[..n], &a[..n], &b[..n], &c[..n]);
    for i in 0..n {
        let v = a[i].mula(b[i], c[i]) + k;
        let q = v.mula(inv, f32::REDONDEO) - f32::REDONDEO;
        d[i] = (-q).mula(p, v);
    }
}

#[inline(never)]
fn msm_exacto(d: &mut [f32], a: &[f32], b: &[f32], c: &[f32], k: f32, p: f32, inv: f32) {
    let n = d.len() / BLOQUE * BLOQUE;
    let (d, a, b, c) = (&mut d[..n], &a[..n], &b[..n], &c[..n]);
    for i in 0..n {
        let v = a[i].mula(b[i], c[i]) + k;
        let q = v.mula(inv, f32::REDONDEO) - f32::REDONDEO;
        d[i] = normal((-q).mula(p, v), p);
    }
}

#[inline(never)]
fn msm_cuad_laxo(d: &mut [f32], a: &[f32], c: &[f32], k: f32, p: f32, inv: f32) {
    let n = d.len() / BLOQUE * BLOQUE;
    let (d, a, c) = (&mut d[..n], &a[..n], &c[..n]);
    for i in 0..n {
        let v = a[i].mula(a[i], c[i]) + k;
        let q = v.mula(inv, f32::REDONDEO) - f32::REDONDEO;
        d[i] = (-q).mula(p, v);
    }
}

/// Ejecuta pares de rondas `(x, y) ↦ (y, (y² + x + k) mod p)` en bloques L1. Dos bucles
/// independientes por par mantienen 32 vectores sin dependencias para saturar las unidades FMA.
#[inline(never)]
fn correr_pares(x: &mut [f32], y: &mut [f32], p: f32, inv: f32, pares: &[[f32; 2]]) {
    let n = x.len().min(y.len()) / BLOQUE * BLOQUE;
    let (x, y) = (&mut x[..n], &mut y[..n]);
    for &[k0, k1] in pares {
        for i in 0..n {
            let v = y[i].mula(y[i], x[i] + k0);
            let q = v.mula(inv, f32::REDONDEO) - f32::REDONDEO;
            x[i] = (-q).mula(p, v);
        }
        for i in 0..n {
            let v = x[i].mula(x[i], y[i] + k1);
            let q = v.mula(inv, f32::REDONDEO) - f32::REDONDEO;
            y[i] = (-q).mula(p, v);
        }
    }
}

#[inline(never)]
fn correr_racha(regs: &mut [Vec<f32>], n: usize, r: &Racha) {
    const W: usize = 256; // 256 f32 = 1 KB por vector (32 vectores AVX2 independientes).
    const K_BLOQUE: usize = 2048; // 2048 pares = 16 KB de claves en L1.
    let (x_id, y_id, dx_id, dy_id) = (r.x as usize, r.y as usize, r.dx as usize, r.dy as usize);
    let (p, inv) = (r.p, r.inv);
    let (pares, resto) = r.ks.as_chunks::<2>();
    let n = n.next_multiple_of(BLOQUE);
    let mut xs = vec![0.0f32; n];
    let mut ys = vec![0.0f32; n];
    xs.copy_from_slice(&regs[x_id][..n]);
    ys.copy_from_slice(&regs[y_id][..n]);
    for bloque in pares.chunks(K_BLOQUE) {
        for ini in (0..n).step_by(W) {
            let fin = (ini + W).min(n);
            correr_pares(&mut xs[ini..fin], &mut ys[ini..fin], p, inv, bloque);
        }
    }
    if let Some(&k) = resto.first() {
        let xc = xs.clone();
        msm_cuad_laxo(&mut xs[..n], &ys[..n], &xc[..n], k, p, inv);
        std::mem::swap(&mut xs, &mut ys);
    }
    regs[dx_id][..n].copy_from_slice(&xs);
    regs[dy_id][..n].copy_from_slice(&ys);
}

impl Codigo32 {
    pub fn resumen(&self) -> String {
        format!("{} instrucciones, {} registros", self.n_ins, self.regs)
    }

    pub fn registros(&self, ancho: usize) -> Vec<Vec<f32>> {
        vec![vec![0.0; ancho.next_multiple_of(64)]; self.regs]
    }

    /// Divide las instrucciones en bloques de L1 y recorre los puntos en tiras de `TIRA32`.
    pub fn correr(&self, regs: &mut [Vec<f32>], n: usize) {
        let n_b = n.next_multiple_of(BLOQUE);
        let paso = if self.regs <= 16 { TIRA32 } else { 512 };
        let bit = |v: bool| if v { 1.0f32 } else { 0.0f32 };
        for p_item in &self.pasos {
            match p_item {
                Paso32::Racha(r) => correr_racha(regs, n, r),
                Paso32::Bloque(ins) => {
                    for bloque in ins.chunks(BLOQUE_INS) {
                        for ini in (0..n_b).step_by(paso) {
                            let fin = (ini + paso).min(n_b);
                            for i in bloque {
                                let mut dst = std::mem::take(&mut regs[i.d as usize]);
                                let d = &mut dst[ini..fin];
                                let (k, p, inv) = (i.k, i.p, i.inv);
                                let r = |j: usize| &regs[i.o[j] as usize][ini..fin];
                                match i.cod {
                                    Cod::MulSumaMod { laxo: true } if i.o[0] == i.o[1] => {
                                        msm_cuad_laxo(d, r(0), r(2), k, p, inv)
                                    }
                                    Cod::MulSumaMod { laxo: true } => msm_laxo(d, r(0), r(1), r(2), k, p, inv),
                                    Cod::MulSumaMod { laxo: false } => msm_exacto(d, r(0), r(1), r(2), k, p, inv),
                                    Cod::Mod { laxo } => {
                                        let f = resto_de(p, inv);
                                        if laxo { una(d, r(0), f) } else { una(d, r(0), |v| normal(f(v), p)) }
                                    }
                                    Cod::Cte => d.fill(k),
                                    Cod::Elegir => tres(d, [r(0), r(1), r(2)], |a, b, c| if c != 0.0 { a } else { b }),
                                    Cod::RR(o) | Cod::RK(o) | Cod::KR(o) => {
                                        macro_rules! op {
                                            ($f:expr) => {{
                                                let f = $f;
                                                match i.cod {
                                                    Cod::RR(_) => dos(d, r(0), r(1), f),
                                                    Cod::RK(_) => una(d, r(0), |a| f(a, k)),
                                                    _ => una(d, r(0), |b| f(k, b)),
                                                }
                                            }};
                                        }
                                        match o {
                                            Op::Suma => op!(|a: f32, b: f32| a + b),
                                            Op::Resta => op!(|a: f32, b: f32| a - b),
                                            Op::Mul => op!(|a: f32, b: f32| a * b),
                                            Op::Neg => op!(|a: f32, _: f32| -a),
                                            Op::Igual => op!(|a: f32, b: f32| bit(a == b)),
                                            Op::Distinto => op!(|a: f32, b: f32| bit(a != b)),
                                            Op::Menor => op!(|a: f32, b: f32| bit(a < b)),
                                            Op::MenorIgual => op!(|a: f32, b: f32| bit(a <= b)),
                                            _ => op!(|a: f32, b: f32| escalar(o, a as f64, b as f64) as f32),
                                        }
                                    }
                                }
                                regs[i.d as usize] = dst;
                            }
                        }
                    }
                }
            }
        }
    }
}
