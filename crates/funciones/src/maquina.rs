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
}

/// Una lista de instrucciones con sus registros.
pub struct Codigo {
    ins: Vec<Ins>,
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
            v.push(Ins { cod: i.cod, d, o, k: i.k, p: i.p });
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
fn resto_de<T: Real>(p: T) -> impl Fn(T) -> T {
    let inv = T::de(1.0 / p.a());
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

    /// Ejecuta todo sobre los `n` primeros puntos de cada registro.
    pub fn correr<T: Real>(&self, regs: &mut [Vec<T>], n: usize) {
        let n = n.next_multiple_of(BLOQUE);
        let bit = |v: bool| if v { T::UNO } else { T::default() };
        for i in &self.ins {
            let mut dst = std::mem::take(&mut regs[i.d as usize]);
            let d = &mut dst[..n];
            let (k, p) = (T::de(i.k), T::de(i.p));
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
                    let f = resto_de(p);
                    if laxo { una(d, r(0), f) } else { una(d, r(0), |v| normal(f(v), p)) }
                }
                Cod::MulSumaMod { laxo } => {
                    let f = resto_de(p);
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
