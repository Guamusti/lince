//! Funciones PostScript (tipo 4). Dos caminos que dan lo mismo:
//!
//! - **Compilado**: el programa se ejecuta una vez con símbolos en la pila (no hay bucles, y la altura
//!   de la pila casi siempre se sabe) y queda como una lista de operaciones entre registros (`ssa`),
//!   que se evalúa por lotes.
//! - **Intérprete**: punto a punto con una pila de verdad, para los programas en que no se sabe la
//!   altura de la pila (un `if` que deja cosas de más, un `roll` con argumentos calculados).

use crate::num::{Op, escalar};
use crate::ssa::{Compilado, Grafo, Id, Tipo};

/// Pila de PostScript en una función: la especificación pide 100; se admite más.
const TOPE_PILA: usize = 4096;
const TOPE_NIVEL: usize = 64;
/// Operadores que se aceptan en un programa.
const TOPE_OPS: usize = 8 << 20;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ins {
    Num(f64, bool), // si es entero
    Op(Op),
    /// `not`, `and`, `or`, `xor`: según el tipo de los operandos.
    Logica(u8),
    /// `ge` y `gt` se escriben con los operandos al revés.
    AlReves(Op),
    Pop,
    Exch,
    Dup,
    Copy,
    Index,
    Roll,
    /// Bloque: hasta qué instrucción llega (excluida).
    Bloque(u32),
    If,
    IfElse,
    Nada,
}

pub struct Programa {
    ins: Vec<Ins>,
    compilado: Option<Compilado>,
    salidas: usize,
}

/// Clase de cada byte para el analizador léxico: 0 espacio, 1 regular, 2 `{`, 3 `}`, 4 `%`.
const CLASE: [u8; 256] = {
    let mut t = [1u8; 256];
    t[b' ' as usize] = 0;
    t[b'\n' as usize] = 0;
    t[b'\r' as usize] = 0;
    t[b'\t' as usize] = 0;
    t[0x0c] = 0;
    t[0] = 0;
    t[b'{' as usize] = 2;
    t[b'}' as usize] = 3;
    t[b'%' as usize] = 4;
    t
};

/// Potencias exactas de 10 en f64 (hasta 10^22 son exactas bit a bit).
const POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18, 1e19, 1e20,
    1e21, 1e22,
];

fn leer(src: &[u8]) -> Option<Vec<Ins>> {
    let mut v = Vec::with_capacity(src.len() / 3);
    let mut abiertos: Vec<usize> = Vec::new();
    let mut i = 0;
    let len = src.len();
    let mut empezado = false;
    while i < len {
        match CLASE[src[i] as usize] {
            0 => i += 1,
            1 => {
                let ini = i;
                i += 1;
                while i < len && CLASE[src[i] as usize] == 1 {
                    i += 1;
                }
                v.push(palabra(&src[ini..i])?);
                if v.len() > TOPE_OPS {
                    return None;
                }
            }
            2 => {
                i += 1;
                if !empezado {
                    empezado = true;
                    continue;
                }
                if abiertos.len() >= TOPE_NIVEL {
                    return None;
                }
                abiertos.push(v.len());
                v.push(Ins::Bloque(0));
            }
            3 => {
                i += 1;
                match abiertos.pop() {
                    Some(a) => v[a] = Ins::Bloque(v.len() as u32),
                    None => return Some(v), // fin del programa
                }
            }
            _ => {
                i += 1;
                while i < len && src[i] != b'\n' && src[i] != b'\r' {
                    i += 1;
                }
            }
        }
    }
    // Sin la llave final: vale si no quedan bloques abiertos.
    abiertos.is_empty().then_some(v)
}

#[inline]
fn numero_rapido(p: &[u8]) -> Option<Ins> {
    let mut idx = 0;
    let neg = match p[0] {
        b'-' => {
            idx = 1;
            true
        }
        b'+' => {
            idx = 1;
            false
        }
        _ => false,
    };
    if idx >= p.len() {
        return None;
    }
    let mut val = 0u64;
    let mut digitos = 0usize;
    let mut frac = 0usize;
    let mut punto = false;
    while idx < p.len() {
        let c = p[idx];
        if c.is_ascii_digit() {
            if digitos >= 15 {
                return None;
            }
            val = val * 10 + (c - b'0') as u64;
            digitos += 1;
            if punto {
                frac += 1;
            }
        } else if c == b'.' && !punto {
            punto = true;
        } else {
            return None;
        }
        idx += 1;
    }
    if digitos == 0 || frac >= POW10.len() {
        return None;
    }
    // Tanto `val` (<= 10^15 < 2^53) como `POW10[frac]` (<= 10^22) son exactos en f64,
    // así que una sola división IEEE-754 redondea idéntico a `str::parse::<f64>`.
    let mut x = val as f64;
    if frac > 0 {
        x /= POW10[frac];
    }
    if neg {
        x = -x;
    }
    Some(Ins::Num(x, !punto))
}

#[inline]
fn palabra(p: &[u8]) -> Option<Ins> {
    let b0 = p[0];
    if matches!(b0, b'0'..=b'9' | b'-' | b'+' | b'.') {
        if let Some(ins) = numero_rapido(p) {
            return Some(ins);
        }
        let s = std::str::from_utf8(p).ok()?;
        let entero = !p.iter().any(|c| matches!(c, b'.' | b'e' | b'E'));
        return s.parse::<f64>().ok().map(|x| Ins::Num(x, entero));
    }
    Some(match p.len() {
        2 => match p {
            b"if" => Ins::If,
            b"lt" => Ins::Op(Op::Menor),
            b"gt" => Ins::AlReves(Op::Menor),
            b"le" => Ins::Op(Op::MenorIgual),
            b"ge" => Ins::AlReves(Op::MenorIgual),
            b"eq" => Ins::Op(Op::Igual),
            b"ne" => Ins::Op(Op::Distinto),
            b"or" => Ins::Logica(1),
            b"ln" => Ins::Op(Op::Ln),
            _ => return None,
        },
        3 => match p {
            b"mul" => Ins::Op(Op::Mul),
            b"dup" => Ins::Dup,
            b"add" => Ins::Op(Op::Suma),
            b"sub" => Ins::Op(Op::Resta),
            b"pop" => Ins::Pop,
            b"sin" => Ins::Op(Op::Seno),
            b"abs" => Ins::Op(Op::Abs),
            b"neg" => Ins::Op(Op::Neg),
            b"not" => Ins::Logica(3),
            b"mod" => Ins::Op(Op::Mod),
            b"div" => Ins::Op(Op::Div),
            b"and" => Ins::Logica(0),
            b"xor" => Ins::Logica(2),
            b"cos" => Ins::Op(Op::Coseno),
            b"exp" => Ins::Op(Op::Exp),
            b"log" => Ins::Op(Op::Log),
            b"cvi" => Ins::Op(Op::Truncar),
            b"cvr" => Ins::Nada,
            _ => return None,
        },
        4 => match p {
            b"exch" => Ins::Exch,
            b"copy" => Ins::Copy,
            b"roll" => Ins::Roll,
            b"idiv" => Ins::Op(Op::DivEnt),
            b"sqrt" => Ins::Op(Op::Raiz),
            b"atan" => Ins::Op(Op::Atan),
            b"true" => Ins::Num(1.0, false),
            _ => return None,
        },
        5 => match p {
            b"index" => Ins::Index,
            b"floor" => Ins::Op(Op::Suelo),
            b"round" => Ins::Op(Op::Redondeo),
            b"false" => Ins::Num(0.0, false),
            _ => return None,
        },
        6 => match p {
            b"ifelse" => Ins::IfElse,
            _ => return None,
        },
        7 => match p {
            b"ceiling" => Ins::Op(Op::Techo),
            _ => return None,
        },
        8 => match p {
            b"truncate" => Ins::Op(Op::Truncar),
            b"bitshift" => Ins::Op(Op::Desplazar),
            _ => return None,
        },
        _ => return None,
    })
}

fn unaria(op: Op) -> bool {
    matches!(
        op,
        Op::Neg
            | Op::Abs
            | Op::Techo
            | Op::Suelo
            | Op::Redondeo
            | Op::Truncar
            | Op::Raiz
            | Op::Seno
            | Op::Coseno
            | Op::Ln
            | Op::Log
    )
}

/// `true` y `false` se leen como números: su tipo solo importa para `not`, `and`, `or` y `xor`.
fn logica(k: u8, bool_: bool) -> Op {
    match (k, bool_) {
        (0, true) => Op::Y,
        (1, true) => Op::O,
        (2, true) => Op::Xor,
        (_, true) => Op::No,
        (0, false) => Op::YBits,
        (1, false) => Op::OBits,
        (2, false) => Op::XorBits,
        (_, false) => Op::NoBits,
    }
}

/// Pila de roll: los `n` de arriba giran `j` hacia arriba.
fn rodar<T>(p: &mut [T], n: i64, j: i64) -> Option<()> {
    if n < 0 || n as usize > p.len() {
        return None;
    }
    if n > 0 {
        let l = p.len();
        p[l - n as usize..].rotate_right(j.rem_euclid(n) as usize);
    }
    Some(())
}

/// Ejecuta con símbolos. `None` si la altura de la pila no se puede saber.
fn simbolico(
    ins: &[Ins],
    mut i: usize,
    fin: usize,
    p: &mut Vec<(Id, Tipo)>,
    g: &mut Grafo,
    libres: &mut Vec<Vec<(Id, Tipo)>>,
) -> Option<()> {
    let entero = |g: &Grafo, v: (Id, Tipo)| g.constante_de(v.0).filter(|k| k.fract() == 0.0).map(|k| k as i64);
    while i < fin {
        match ins[i] {
            Ins::Num(x, ent) => p.push((g.cte(x), if ent { Tipo::Entero } else { Tipo::Real })),
            Ins::Op(op) => {
                if unaria(op) {
                    let (a, t) = p.pop()?;
                    let t = if op == Op::Truncar { Tipo::Entero } else { t };
                    p.push((g.nodo(op, a, a), t));
                } else {
                    let (b, tb) = p.pop()?;
                    let (a, ta) = p.pop()?;
                    let t = match op {
                        Op::Igual | Op::Distinto | Op::Menor | Op::MenorIgual => Tipo::Bool,
                        Op::DivEnt | Op::Mod | Op::Desplazar => Tipo::Entero,
                        Op::Suma | Op::Resta | Op::Mul if ta == Tipo::Entero && tb == Tipo::Entero => Tipo::Entero,
                        _ => Tipo::Real,
                    };
                    p.push((g.nodo(op, a, b), t));
                }
            }
            Ins::AlReves(op) => {
                let (b, _) = p.pop()?;
                let (a, _) = p.pop()?;
                p.push((g.nodo(op, b, a), Tipo::Bool));
            }
            Ins::Logica(k) => {
                let (b, tb) = p.pop()?;
                if k == 3 {
                    p.push((g.nodo(logica(k, tb == Tipo::Bool), b, b), tb));
                } else {
                    let (a, ta) = p.pop()?;
                    let es_bool = ta == Tipo::Bool || tb == Tipo::Bool;
                    p.push((g.nodo(logica(k, es_bool), a, b), if es_bool { Tipo::Bool } else { Tipo::Entero }));
                }
            }
            Ins::Pop => {
                p.pop()?;
            }
            Ins::Exch => {
                let n = p.len();
                if n < 2 {
                    return None;
                }
                p.swap(n - 1, n - 2);
            }
            Ins::Dup => p.push(*p.last()?),
            Ins::Copy => {
                let n = p.pop().and_then(|v| entero(g, v)).filter(|&n| n >= 0 && n as usize <= p.len())? as usize;
                p.extend_from_within(p.len() - n..);
            }
            Ins::Index => {
                let n = p.pop().and_then(|v| entero(g, v)).filter(|&n| n >= 0 && (n as usize) < p.len())? as usize;
                p.push(p[p.len() - 1 - n]);
            }
            Ins::Roll => {
                let j = p.pop().and_then(|v| entero(g, v))?;
                let n = p.pop().and_then(|v| entero(g, v))?;
                rodar(p, n, j)?;
            }
            Ins::Bloque(f1) => {
                let f1 = f1 as usize;
                let (si, no, sig) = match *ins.get(f1)? {
                    Ins::If => ((i + 1, f1), None, f1 + 1),
                    Ins::Bloque(f2) if ins.get(f2 as usize) == Some(&Ins::IfElse) => {
                        ((i + 1, f1), Some((f1 + 1, f2 as usize)), f2 as usize + 1)
                    }
                    _ => return None,
                };
                let (c, _) = p.pop()?;
                let mut a = libres.pop().unwrap_or_default();
                a.clear();
                a.extend_from_slice(p);
                simbolico(ins, si.0, si.1, &mut a, g, libres)?;
                if let Some((x, y)) = no {
                    simbolico(ins, x, y, p, g, libres)?;
                }
                if a.len() != p.len() {
                    libres.push(a);
                    return None;
                }
                for (slot, &(x, tx)) in p.iter_mut().zip(&a) {
                    let (y, ty) = *slot;
                    *slot = (g.elegir(c, x, y), if tx == ty { tx } else { Tipo::Real });
                }
                libres.push(a);
                i = sig;
                continue;
            }
            Ins::If | Ins::IfElse => return None,
            Ins::Nada => {}
        }
        if p.len() > TOPE_PILA {
            return None;
        }
        i += 1;
    }
    Some(())
}

impl Programa {
    /// Lee y compila un programa. `None` si no es una función tipo 4 válida.
    pub fn new(src: &[u8], dominio: &[(f64, f64)], salidas: usize) -> Option<Programa> {
        let ins = leer(src)?;
        let mut g = Grafo::con_capacidad(dominio, ins.len() / 2);
        let mut pila: Vec<(Id, Tipo)> = (0..dominio.len()).map(|i| (g.entrada(i), Tipo::Real)).collect();
        let mut libres: Vec<Vec<(Id, Tipo)>> = Vec::new();
        // `true` y `false` llegan como reales: se marcan aquí para que la lógica sepa su tipo.
        let compilado = simbolico(&ins, 0, ins.len(), &mut pila, &mut g, &mut libres)
            .filter(|_| pila.len() >= salidas)
            .and_then(|_| g.compilar(pila[pila.len() - salidas..].iter().map(|v| v.0).collect()));
        // El programa solo hace falta si no se pudo compilar.
        let ins = if compilado.is_some() { vec![] } else { ins };
        Some(Programa { ins, compilado, salidas })
    }

    /// Solo con el intérprete, para comparar.
    #[doc(hidden)]
    pub fn sin_compilar(src: &[u8], salidas: usize) -> Option<Programa> {
        Some(Programa { ins: leer(src)?, compilado: None, salidas })
    }

    #[doc(hidden)]
    pub fn resumen(&self) -> String {
        self.compilado.as_ref().map_or("intérprete".into(), Compilado::resumen)
    }

    #[doc(hidden)]
    pub fn bucles(&self) -> usize {
        self.compilado.as_ref().map_or(0, Compilado::bucles)
    }

    pub fn evaluar(&self, n: usize, ent: &[Vec<f64>], sal: &mut [Vec<f64>]) {
        if let Some(c) = &self.compilado {
            return c.evaluar(n, ent, sal);
        }
        let mut pila: Vec<(f64, bool)> = Vec::new();
        for k in 0..n {
            pila.clear();
            pila.extend(ent.iter().map(|e| (e[k], false)));
            self.interpretar(0, self.ins.len(), &mut pila);
            // Las salidas son lo de arriba de la pila; si faltan, 0.
            for (j, s) in sal.iter_mut().enumerate() {
                s[k] = pila.len().checked_sub(self.salidas - j).map_or(0.0, |i| pila[i].0);
            }
        }
    }

    /// Un error de pila termina el programa con lo que haya.
    fn interpretar(&self, mut i: usize, fin: usize, p: &mut Vec<(f64, bool)>) -> Option<()> {
        while i < fin {
            match self.ins[i] {
                Ins::Num(x, _) => p.push((x, false)),
                Ins::Op(op) => {
                    if unaria(op) {
                        let a = p.pop()?.0;
                        p.push((escalar(op, a, a), false));
                    } else {
                        let b = p.pop()?.0;
                        let a = p.pop()?.0;
                        p.push((escalar(op, a, b), matches!(op, Op::Igual | Op::Distinto | Op::Menor | Op::MenorIgual)));
                    }
                }
                Ins::AlReves(op) => {
                    let b = p.pop()?.0;
                    let a = p.pop()?.0;
                    p.push((escalar(op, b, a), true));
                }
                Ins::Logica(k) => {
                    let (b, tb) = p.pop()?;
                    let (a, ta) = if k == 3 { (b, tb) } else { p.pop()? };
                    let es_bool = ta || tb;
                    p.push((escalar(logica(k, es_bool), a, b), es_bool));
                }
                Ins::Pop => {
                    p.pop()?;
                }
                Ins::Exch => {
                    let n = p.len();
                    if n < 2 {
                        return None;
                    }
                    p.swap(n - 1, n - 2);
                }
                Ins::Dup => p.push(*p.last()?),
                Ins::Copy => {
                    let n = p.pop()?.0;
                    if !(n >= 0.0 && n <= p.len() as f64) {
                        return None;
                    }
                    p.extend_from_within(p.len() - n as usize..);
                }
                Ins::Index => {
                    let n = p.pop()?.0;
                    if !(n >= 0.0 && n < p.len() as f64) {
                        return None;
                    }
                    p.push(p[p.len() - 1 - n as usize]);
                }
                Ins::Roll => {
                    let j = p.pop()?.0;
                    let n = p.pop()?.0;
                    rodar(p, n as i64, j as i64)?;
                }
                Ins::Bloque(f1) => {
                    let f1 = f1 as usize;
                    match *self.ins.get(f1)? {
                        Ins::If => {
                            if p.pop()?.0 != 0.0 {
                                self.interpretar(i + 1, f1, p)?;
                            }
                            i = f1 + 1;
                        }
                        Ins::Bloque(f2) if self.ins.get(f2 as usize) == Some(&Ins::IfElse) => {
                            if p.pop()?.0 != 0.0 {
                                self.interpretar(i + 1, f1, p)?;
                            } else {
                                self.interpretar(f1 + 1, f2 as usize, p)?;
                            }
                            i = f2 as usize + 1;
                        }
                        _ => return None,
                    }
                    continue;
                }
                Ins::If | Ins::IfElse => return None,
                Ins::Nada => {}
            }
            if p.len() > TOPE_PILA {
                return None;
            }
            i += 1;
        }
        Some(())
    }
}
