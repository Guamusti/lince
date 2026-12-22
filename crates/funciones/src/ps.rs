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

fn leer(src: &[u8]) -> Option<Vec<Ins>> {
    let mut v = Vec::with_capacity(src.len() / 4);
    let mut abiertos: Vec<usize> = Vec::new();
    let mut i = 0;
    let mut empezado = false;
    let regular = |c: u8| !matches!(c, b' ' | b'\n' | b'\r' | b'\t' | 0x0c | 0 | b'{' | b'}' | b'%');
    while i < src.len() {
        match src[i] {
            b'%' => {
                while i < src.len() && src[i] != b'\n' && src[i] != b'\r' {
                    i += 1;
                }
            }
            b'{' => {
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
            b'}' => {
                i += 1;
                match abiertos.pop() {
                    Some(a) => v[a] = Ins::Bloque(v.len() as u32),
                    None => return Some(v), // fin del programa
                }
            }
            c if regular(c) => {
                let ini = i;
                while i < src.len() && regular(src[i]) {
                    i += 1;
                }
                v.push(palabra(&src[ini..i])?);
                if v.len() > TOPE_OPS {
                    return None;
                }
            }
            _ => i += 1,
        }
    }
    // Sin la llave final: vale si no quedan bloques abiertos.
    abiertos.is_empty().then_some(v)
}

fn palabra(p: &[u8]) -> Option<Ins> {
    if matches!(p[0], b'0'..=b'9' | b'-' | b'+' | b'.') {
        // Casi todos son enteros cortos.
        if p.len() <= 9 && p.iter().all(u8::is_ascii_digit) {
            let x = p.iter().fold(0u32, |x, c| x * 10 + (c - b'0') as u32);
            return Some(Ins::Num(x as f64, true));
        }
        let s = std::str::from_utf8(p).ok()?;
        let entero = !p.iter().any(|c| matches!(c, b'.' | b'e' | b'E'));
        return s.parse::<f64>().ok().map(|x| Ins::Num(x, entero));
    }
    Some(match p {
        b"add" => Ins::Op(Op::Suma),
        b"sub" => Ins::Op(Op::Resta),
        b"mul" => Ins::Op(Op::Mul),
        b"div" => Ins::Op(Op::Div),
        b"idiv" => Ins::Op(Op::DivEnt),
        b"mod" => Ins::Op(Op::Mod),
        b"neg" => Ins::Op(Op::Neg),
        b"abs" => Ins::Op(Op::Abs),
        b"ceiling" => Ins::Op(Op::Techo),
        b"floor" => Ins::Op(Op::Suelo),
        b"round" => Ins::Op(Op::Redondeo),
        b"truncate" | b"cvi" => Ins::Op(Op::Truncar),
        b"cvr" => Ins::Nada,
        b"sqrt" => Ins::Op(Op::Raiz),
        b"sin" => Ins::Op(Op::Seno),
        b"cos" => Ins::Op(Op::Coseno),
        b"atan" => Ins::Op(Op::Atan),
        b"exp" => Ins::Op(Op::Exp),
        b"ln" => Ins::Op(Op::Ln),
        b"log" => Ins::Op(Op::Log),
        b"eq" => Ins::Op(Op::Igual),
        b"ne" => Ins::Op(Op::Distinto),
        b"lt" => Ins::Op(Op::Menor),
        b"le" => Ins::Op(Op::MenorIgual),
        b"gt" => Ins::AlReves(Op::Menor),
        b"ge" => Ins::AlReves(Op::MenorIgual),
        b"and" => Ins::Logica(0),
        b"or" => Ins::Logica(1),
        b"xor" => Ins::Logica(2),
        b"not" => Ins::Logica(3),
        b"bitshift" => Ins::Op(Op::Desplazar),
        b"true" => Ins::Num(1.0, false),
        b"false" => Ins::Num(0.0, false),
        b"pop" => Ins::Pop,
        b"exch" => Ins::Exch,
        b"dup" => Ins::Dup,
        b"copy" => Ins::Copy,
        b"index" => Ins::Index,
        b"roll" => Ins::Roll,
        b"if" => Ins::If,
        b"ifelse" => Ins::IfElse,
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
fn simbolico(ins: &[Ins], mut i: usize, fin: usize, p: &mut Vec<(Id, Tipo)>, g: &mut Grafo) -> Option<()> {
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
                let mut a = p.clone();
                simbolico(ins, si.0, si.1, &mut a, g)?;
                let mut b = std::mem::take(p);
                if let Some((x, y)) = no {
                    simbolico(ins, x, y, &mut b, g)?;
                }
                if a.len() != b.len() {
                    return None;
                }
                *p = a
                    .iter()
                    .zip(&b)
                    .map(|(&(x, tx), &(y, ty))| (g.elegir(c, x, y), if tx == ty { tx } else { Tipo::Real }))
                    .collect();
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
        let mut g = Grafo::new(dominio);
        let mut pila: Vec<(Id, Tipo)> = (0..dominio.len()).map(|i| (g.entrada(i), Tipo::Real)).collect();
        // `true` y `false` llegan como reales: se marcan aquí para que la lógica sepa su tipo.
        let compilado = simbolico(&ins, 0, ins.len(), &mut pila, &mut g)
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
