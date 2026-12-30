//! Forma intermedia de una función tipo 4: un grafo de operaciones sin pila ni saltos.
//!
//! Al construirlo se normaliza (constantes plegadas, operandos conmutativos en orden, restas de
//! constantes como sumas) para que dos formas de escribir lo mismo den los mismos nodos, y se lleva de
//! cada valor un intervalo y si es entero seguro. Con eso, `compilar` parte el programa en tramos:
//!
//! - **bucles**: el mismo trozo repetido, que cada punto recorre a su ritmo (ver `bucle`);
//! - **enteros pequeños**: todo exacto en f32, con el doble de puntos por registro;
//! - **el resto**, en f64.

use std::ops::Range;

use crate::bucle::{self, Bucle};
use crate::maquina::Real;
use crate::mezcla::Tabla;
use crate::num::{Op, escalar};

pub use crate::maquina::{Codigo, Codigo32, Reparto};
use crate::maquina::{Abstracta, Cod, TOPE_REGS};

/// Un valor: un nodo, una constante o una entrada, según los dos bits de arriba.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id(u32);

const ES_ENTRADA: u32 = 1 << 30;
const ES_CTE: u32 = 1 << 31;
pub const NADIE: Id = Id(u32::MAX);

impl Id {
    pub fn nodo(self) -> Option<usize> {
        (self.0 < ES_ENTRADA).then_some(self.0 as usize)
    }

    pub fn de_nodo(i: usize) -> Id {
        Id(i as u32)
    }

    #[inline(always)]
    pub fn crudo(self) -> u32 {
        self.0
    }

    fn cte(self) -> Option<usize> {
        (self.0 & ES_CTE != 0 && self != NADIE).then_some((self.0 & !ES_CTE) as usize)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tipo {
    Entero,
    Real,
    Bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Nodo {
    pub op: Op,
    pub a: Id,
    pub b: Id,
    pub c: Id,
}

impl Nodo {
    pub fn operandos(&self) -> [Id; 3] {
        [self.a, self.b, self.c]
    }
}

/// Lo que se sabe de un valor. `entero`: seguro que es un entero finito.
#[derive(Debug, Clone, Copy)]
struct Info {
    min: f64,
    max: f64,
    entero: bool,
}

const NI_IDEA: Info = Info { min: f64::NEG_INFINITY, max: f64::INFINITY, entero: false };
const EXACTO64: f64 = (1u64 << 53) as f64;
const EXACTO32: f64 = (1u32 << 24) as f64;

impl Info {
    fn mayor(&self) -> f64 {
        self.min.abs().max(self.max.abs())
    }
    fn cabe32(&self) -> bool {
        self.entero && self.mayor() <= EXACTO32
    }
}

const VACIO: u32 = u32::MAX;
const DESBORDE: u32 = u32::MAX - 1;
const LIMITE_CADENA: usize = 16;

pub struct Grafo {
    pub nodos: Vec<Nodo>,
    info: Vec<Info>,
    /// CSE exacto en L1: lista enlazada de nodos cuyo operando-nodo máximo es `m`.
    /// Si una cadena supera `LIMITE_CADENA`, se vuelca a `ya` y queda marcada con `DESBORDE`.
    cabeza: Vec<u32>,
    sig: Vec<u32>,
    ya: Tabla<Nodo, u32>,
    ctes: Vec<f64>,
    ya_ctes: Tabla<u64, u32>,
    entradas: Vec<Info>,
}

fn conmuta(op: Op) -> bool {
    matches!(
        op,
        Op::Suma | Op::Mul | Op::Igual | Op::Distinto | Op::Y | Op::O | Op::Xor | Op::YBits | Op::OBits | Op::XorBits
    )
}

impl Grafo {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(dominio: &[(f64, f64)]) -> Grafo {
        Self::con_capacidad(dominio, 0)
    }

    pub fn con_capacidad(dominio: &[(f64, f64)], cap: usize) -> Grafo {
        Grafo {
            nodos: Vec::with_capacity(cap),
            info: Vec::with_capacity(cap),
            cabeza: Vec::with_capacity(cap),
            sig: Vec::with_capacity(cap),
            ya: Tabla::default(),
            ctes: Vec::with_capacity(64),
            ya_ctes: Tabla::default(),
            entradas: dominio.iter().map(|&(min, max)| Info { min, max: max.max(min), entero: false }).collect(),
        }
    }

    pub fn entrada(&self, i: usize) -> Id {
        Id(i as u32 | ES_ENTRADA)
    }

    pub fn cte(&mut self, x: f64) -> Id {
        let ctes = &mut self.ctes;
        let i = *self.ya_ctes.entry(x.to_bits()).or_insert_with(|| {
            ctes.push(x);
            ctes.len() as u32 - 1
        });
        Id(i | ES_CTE)
    }

    pub fn constante_de(&self, v: Id) -> Option<f64> {
        v.cte().map(|i| self.ctes[i])
    }

    fn info(&self, v: Id) -> Info {
        if let Some(x) = self.constante_de(v) {
            return if x.is_nan() { NI_IDEA } else { Info { min: x, max: x, entero: x.fract() == 0.0 } };
        }
        match v.nodo() {
            Some(i) => self.info[i],
            None => self.entradas[(v.0 & !ES_ENTRADA) as usize],
        }
    }

    /// Si el valor es un entero y le caben `veces` sumas de `paso` sin perder exactitud.
    pub fn acumula(&self, v: Id, paso: f64, veces: usize) -> bool {
        let i = self.info(v);
        i.entero && paso.fract() == 0.0 && i.mayor() + paso.abs() * veces as f64 <= EXACTO64 / 4.0
    }

    pub fn nodo(&mut self, op: Op, mut a: Id, mut b: Id) -> Id {
        if let (Some(x), Some(y)) = (self.constante_de(a), self.constante_de(b)) {
            return self.cte(escalar(op, x, y));
        }
        if op == Op::Resta
            && let Some(k) = self.constante_de(b)
        {
            let k = self.cte(-k);
            return self.nodo(Op::Suma, a, k);
        }
        if let Some((op, a, b)) = self.reescribir(op, a, b) {
            return self.nodo(op, a, b);
        }
        // Las constantes son los identificadores más altos: quedan a la derecha.
        if conmuta(op) && a > b {
            std::mem::swap(&mut a, &mut b);
        }
        if op == Op::Mul && self.constante_de(b) == Some(1.0) {
            return a;
        }
        if matches!(op, Op::Truncar | Op::Suelo | Op::Techo | Op::Redondeo) && self.info(a).entero {
            return a;
        }
        let info = self.estimar(op, a, b);
        self.meter(Nodo { op, a, b, c: NADIE }, info)
    }

    /// La forma preferida de una operación que se puede escribir de varias. Todas dan los mismos bits, menos
    /// el signo de un cero, que no se puede ver (ver `num`).
    fn reescribir(&mut self, op: Op, a: Id, b: Id) -> Option<(Op, Id, Id)> {
        let de = |v: Id| v.nodo().map(|i| self.nodos[i]);
        let neg = |v: Id| de(v).filter(|n| n.op == Op::Neg).map(|n| n.a);
        let resta = |v: Id| de(v).filter(|n| n.op == Op::Resta).map(|n| (n.a, n.b));
        let cero = |v: Id| self.constante_de(v) == Some(0.0);
        match op {
            Op::Suma if a == b => {
                let dos = self.cte(2.0);
                Some((Op::Mul, a, dos))
            }
            Op::Suma if cero(a) => Some((Op::Mul, b, self.cte(1.0))),
            Op::Suma if cero(b) => Some((Op::Mul, a, self.cte(1.0))),
            Op::Suma => match (neg(a), neg(b)) {
                (_, Some(b)) => Some((Op::Resta, a, b)),
                (Some(a), _) => Some((Op::Resta, b, a)),
                _ => None,
            },
            Op::Resta if cero(a) => Some((Op::Neg, b, b)),
            // a − (c − d) es a + (d − c).
            Op::Resta => match (neg(b), resta(b)) {
                (Some(b), _) => Some((Op::Suma, a, b)),
                (_, Some((c, d))) => Some((Op::Suma, a, self.nodo(Op::Resta, d, c))),
                _ => None,
            },
            Op::Neg => match (neg(a), resta(a)) {
                (Some(a), _) => Some((Op::Mul, a, self.cte(1.0))),
                (_, Some((c, d))) => Some((Op::Resta, d, c)),
                _ => None,
            },
            // |c − d| y |d − c| dan los mismos bits en IEEE-754: se deja siempre el orden menor primero.
            Op::Abs => {
                let (c, d) = resta(a)?;
                (c > d).then(|| {
                    let r = self.nodo(Op::Resta, d, c);
                    (Op::Abs, r, r)
                })
            }
            Op::Mul if self.constante_de(b) == Some(-1.0) => Some((Op::Neg, a, a)),
            Op::Mul if self.constante_de(a) == Some(-1.0) => Some((Op::Neg, b, b)),
            // El inverso de una potencia de dos es exacto.
            Op::Div => {
                let k = self.constante_de(b).filter(|k| (1e-100..1e100).contains(&k.abs()))?;
                let mantisa = k.to_bits() & ((1 << 52) - 1);
                (mantisa == 0).then(|| (Op::Mul, a, self.cte(1.0 / k)))
            }
            Op::No => {
                let n = de(a)?;
                match n.op {
                    Op::Menor => Some((Op::MenorIgual, n.b, n.a)),
                    Op::MenorIgual => Some((Op::Menor, n.b, n.a)),
                    Op::Igual => Some((Op::Distinto, n.a, n.b)),
                    Op::Distinto => Some((Op::Igual, n.a, n.b)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `c ? a : b`.
    pub fn elegir(&mut self, c: Id, a: Id, b: Id) -> Id {
        if a == b {
            return a;
        }
        if let Some(k) = self.constante_de(c) {
            return if k != 0.0 { a } else { b };
        }
        if let Some(n) = c.nodo().map(|i| self.nodos[i]) {
            // De una condición y su contraria, siempre la misma.
            match n.op {
                Op::No => return self.elegir(n.a, b, a),
                Op::MenorIgual | Op::Distinto => {
                    let c = self.nodo(Op::No, c, c);
                    return self.elegir(c, b, a);
                }
                _ => {}
            }
        }
        let (x, y) = (self.info(a), self.info(b));
        let info = Info { min: x.min.min(y.min), max: x.max.max(y.max), entero: x.entero && y.entero };
        self.meter(Nodo { op: Op::Elegir, a, b, c }, info)
    }

    fn meter(&mut self, n: Nodo, info: Info) -> Id {
        let mut max_dep = None;
        for o in [n.a, n.b, n.c] {
            if let Some(j) = o.nodo() {
                max_dep = Some(max_dep.map_or(j, |m: usize| m.max(j)));
            }
        }
        if let Some(m) = max_dep {
            let head = self.cabeza[m];
            if head != DESBORDE {
                let mut cur = head;
                let mut len = 0usize;
                while cur != VACIO {
                    if self.nodos[cur as usize] == n {
                        return Id(cur);
                    }
                    cur = self.sig[cur as usize];
                    len += 1;
                }
                let id = self.nodos.len() as u32;
                self.nodos.push(n);
                self.info.push(info);
                self.cabeza.push(VACIO);
                if len < LIMITE_CADENA {
                    self.sig.push(head);
                    self.cabeza[m] = id;
                    return Id(id);
                }
                // Volcar esta cadena de alto abanico a la tabla auxiliar para mantener O(1).
                self.sig.push(VACIO);
                let mut k = head;
                while k != VACIO {
                    self.ya.insert(self.nodos[k as usize], k);
                    k = self.sig[k as usize];
                }
                self.ya.insert(n, id);
                self.cabeza[m] = DESBORDE;
                return Id(id);
            }
        }
        let nodos = &mut self.nodos;
        let infos = &mut self.info;
        let cabezas = &mut self.cabeza;
        let sigs = &mut self.sig;
        Id(*self.ya.entry(n).or_insert_with(|| {
            let id = nodos.len() as u32;
            nodos.push(n);
            infos.push(info);
            cabezas.push(VACIO);
            sigs.push(VACIO);
            id
        }))
    }

    fn estimar(&self, op: Op, a: Id, b: Id) -> Info {
        let (x, y) = (self.info(a), self.info(b));
        let entre = |min: f64, max: f64, entero: bool| {
            if min.is_nan() || max.is_nan() {
                return NI_IDEA;
            }
            Info { min, max, entero: entero && min.abs().max(max.abs()) <= EXACTO64 }
        };
        let e = x.entero && y.entero;
        match op {
            Op::Suma => entre(x.min + y.min, x.max + y.max, e),
            Op::Resta => entre(x.min - y.max, x.max - y.min, e),
            Op::Mul => {
                let p = [x.min * y.min, x.min * y.max, x.max * y.min, x.max * y.max];
                if p.iter().any(|v| v.is_nan()) {
                    return NI_IDEA;
                }
                entre(p.iter().copied().fold(f64::INFINITY, f64::min), p.iter().copied().fold(f64::NEG_INFINITY, f64::max), e)
            }
            Op::Neg => entre(-x.max, -x.min, x.entero),
            Op::Abs => entre(if x.min > 0.0 { x.min } else { 0.0 }, x.mayor(), x.entero),
            // Sin valores raros a la entrada, un redondeo da un entero.
            Op::Truncar | Op::Suelo | Op::Techo | Op::Redondeo if self.finito(a) => {
                entre(escalar(op, x.min, 0.0), escalar(op, x.max, 0.0), true)
            }
            Op::Mod if e && (y.min > 0.0 || y.max < 0.0) => {
                let m = (y.mayor() - 1.0).min(x.mayor());
                entre(if x.min < 0.0 { -m } else { 0.0 }, if x.max > 0.0 { m } else { 0.0 }, true)
            }
            Op::Igual | Op::Distinto | Op::Menor | Op::MenorIgual | Op::Y | Op::O | Op::Xor | Op::No => entre(0.0, 1.0, true),
            _ => NI_IDEA,
        }
    }

    /// Si es seguro que no es NaN ni infinito: un entero, o una entrada (que ya viene en su dominio).
    fn finito(&self, v: Id) -> bool {
        let i = self.info(v);
        i.mayor() <= EXACTO64 && (i.entero || v.nodo().is_none())
    }

    /// Quita lo que no lleva a ninguna salida y vuelve a numerar.
    fn podar(&mut self, salidas: &mut [Id]) {
        let n = self.nodos.len();
        let mut vivo = vec![false; n];
        for i in salidas.iter().filter_map(|s| s.nodo()) {
            vivo[i] = true;
        }
        let mut vivos = 0usize;
        for i in (0..n).rev() {
            if vivo[i] {
                vivos += 1;
                let nodo = self.nodos[i];
                for o in [nodo.a, nodo.b, nodo.c] {
                    if let Some(j) = o.nodo() {
                        vivo[j] = true;
                    }
                }
            }
        }
        if vivos == n {
            return;
        }
        let mut nuevo = vec![0u32; n];
        let mut k = 0;
        for i in 0..n {
            if vivo[i] {
                let otro = |o: Id| o.nodo().map_or(o, |j| Id(nuevo[j]));
                let nd = self.nodos[i];
                self.nodos[k] = Nodo { op: nd.op, a: otro(nd.a), b: otro(nd.b), c: otro(nd.c) };
                self.info[k] = self.info[i];
                nuevo[i] = k as u32;
                k += 1;
            }
        }
        self.nodos.truncate(k);
        self.info.truncate(k);
        for s in salidas {
            if let Some(i) = s.nodo() {
                *s = Id(nuevo[i]);
            }
        }
    }

    /// `None` si el programa tiene demasiados valores vivos a la vez.
    pub fn compilar(mut self, mut salidas: Vec<Id>) -> Option<Compilado> {
        self.cabeza = Vec::new();
        self.sig = Vec::new();
        self.ya = Tabla::default();
        self.podar(&mut salidas);
        let n = self.nodos.len();
        let repes = bucle::buscar(&self.nodos, &salidas);

        // Tramos: los bucles y, entre ellos, trozos en f32 o en f64.
        let mut tramos: Vec<(Range<usize>, Clase)> = Vec::new();
        let mut i = 0;
        for r in repes.iter().map(Some).chain([None]) {
            let fin = r.map_or(n, |r| r.cuerpo().start);
            self.trocear(i..fin, &mut tramos);
            if let Some(r) = r {
                tramos.push((r.cuerpo().start..r.fin(), Clase::Bucle(*r)));
                i = r.fin();
            }
        }

        // Valores que pasan de un tramo a otro.
        let mut de_tramo = vec![0u32; n];
        for (k, (r, _)) in tramos.iter().enumerate() {
            de_tramo[r.clone()].fill(k as u32);
        }
        let mut cruces = Cruces { de: Tabla::default(), n: self.entradas.len() };
        for i in 0..self.entradas.len() {
            cruces.de.insert(self.entrada(i), i);
        }
        for (k, (r, clase)) in tramos.iter().enumerate() {
            let r = if let Clase::Bucle(b) = clase { b.cuerpo() } else { r.clone() };
            for o in self.nodos[r].iter().flat_map(Nodo::operandos) {
                if o.nodo().is_some_and(|j| de_tramo[j] != k as u32) {
                    cruces.apuntar(o);
                }
            }
        }
        salidas.iter().filter(|s| s.nodo().is_some()).for_each(|&s| cruces.apuntar(s));
        if cruces.n > TOPE_REGS {
            return None;
        }

        let mut hechos = Vec::with_capacity(tramos.len());
        for (r, clase) in tramos {
            hechos.push(match clase {
                Clase::F64 => Tramo::F64(self.recto(r, false, &cruces)?),
                Clase::F32 => {
                    let r = self.recto(r, true, &cruces)?;
                    let vivos: Vec<u16> = r.salen.iter().map(|&(reg, _)| reg).collect();
                    Tramo::F32(Recto32 { codigo: r.codigo.a_f32(&vivos), entran: r.entran, salen: r.salen })
                }
                Clase::Bucle(b) => Tramo::Bucle(Bucle::new(&self, b, &cruces)?),
            });
        }
        let salidas = salidas
            .iter()
            .map(|s| match self.constante_de(*s) {
                Some(k) => Err(k),
                None => Ok(cruces.de[s]),
            })
            .collect();
        Some(Compilado { tramos: hechos, valores: cruces.n, salidas })
    }

    fn cabe32(&self, i: usize) -> bool {
        let n = &self.nodos[i];
        let op = matches!(
            n.op,
            Op::Suma
                | Op::Resta
                | Op::Mul
                | Op::Neg
                | Op::Abs
                | Op::Igual
                | Op::Distinto
                | Op::Menor
                | Op::MenorIgual
                | Op::Y
                | Op::O
                | Op::Xor
                | Op::No
                | Op::Elegir
        ) || self.modulo(n).is_some();
        op && self.info[i].cabe32() && n.operandos().iter().all(|&o| o == NADIE || self.info(o).cabe32())
    }

    /// `v mod p` con v ≥ 0 y p constante, si el cociente se puede redondear en f32.
    fn modulo(&self, n: &Nodo) -> Option<f64> {
        let p = self.constante_de(n.b).filter(|_| n.op == Op::Mod)?;
        let v = self.info(n.a);
        ((2.0..=EXACTO32).contains(&p) && v.min >= 0.0 && v.max / p < (1 << 21) as f64).then_some(p)
    }

    fn trocear(&self, r: Range<usize>, t: &mut Vec<(Range<usize>, Clase)>) {
        const MINIMO: usize = 32;
        let mut desde = r.start;
        let mut i = r.start;
        while i < r.end {
            let ini = i;
            while i < r.end && self.cabe32(i) {
                i += 1;
            }
            if i - ini >= MINIMO {
                if ini > desde {
                    t.push((desde..ini, Clase::F64));
                }
                t.push((ini..i, Clase::F32));
                desde = i;
            }
            i = i.max(ini + 1);
        }
        if r.end > desde {
            t.push((desde..r.end, Clase::F64));
        }
    }

    /// Instrucciones de unos nodos seguidos, aún con identificadores en vez de registros.
    pub fn instrucciones(&self, r: Range<usize>) -> Vec<Abstracta> {
        let mut v = Vec::with_capacity(r.len());
        for i in r {
            self.una(i, &mut v);
        }
        v
    }

    fn una(&self, i: usize, v: &mut Vec<Abstracta>) {
        let n = &self.nodos[i];
        let d = Id::de_nodo(i);
        let (ka, kb) = (self.constante_de(n.a), self.constante_de(n.b));
        if n.op == Op::Elegir {
            for (o, k) in [(n.a, ka), (n.b, kb)] {
                if let Some(k) = k {
                    v.push(Abstracta { cod: Cod::Cte, d: o, o: [NADIE; 3], k, p: 0.0, m: 0.0 });
                }
            }
            v.push(Abstracta { cod: Cod::Elegir, d, o: [n.a, n.b, n.c], k: 0.0, p: 0.0, m: 0.0 });
            return;
        }
        let (cod, o, k) = match (ka, kb) {
            (Some(k), _) => (Cod::KR(n.op), [n.b, NADIE, NADIE], k),
            (_, Some(k)) => (Cod::RK(n.op), [n.a, NADIE, NADIE], k),
            _ => (Cod::RR(n.op), [n.a, n.b, NADIE], 0.0),
        };
        v.push(Abstracta { cod, d, o, k, p: 0.0, m: 0.0 });
    }

    /// Como `instrucciones`, para enteros exactos en f32: `a·b + c + k mod p` va en una sola, y los
    /// restos que solo se usan para calcular otros con el mismo módulo se quedan sin normalizar.
    fn instrucciones32(&self, r: Range<usize>, cruces: &Cruces) -> Vec<Abstracta> {
        let ini = r.start;
        let mut usos = vec![0u32; r.len()];
        // Módulo al que va a parar el valor por todos sus usos: 0, no se sabe aún; NaN, no hay uno solo.
        let mut acaba = vec![0f64; r.len()];
        for i in r.clone().rev() {
            let n = &self.nodos[i];
            if cruces.de.contains_key(&Id::de_nodo(i)) {
                acaba[i - ini] = f64::NAN;
                usos[i - ini] += 2;
            }
            let positivos = || self.info(n.a).min >= 0.0 && self.info(n.b).min >= 0.0;
            let deja = match n.op {
                Op::Mod => self.modulo(n).unwrap_or(f64::NAN),
                Op::Suma | Op::Mul if positivos() => acaba[i - ini],
                _ => f64::NAN,
            };
            for j in n.operandos().iter().filter_map(|o| o.nodo()).filter(|&j| j >= ini) {
                usos[j - ini] += 1;
                let a = &mut acaba[j - ini];
                *a = if *a == 0.0 || *a == deja { deja } else { f64::NAN };
            }
        }
        let mut absorbido = vec![false; r.len()];
        let mut fundidas: Vec<(usize, Abstracta)> = Vec::new();
        for i in r.clone().rev() {
            if let Some(p) = self.modulo(&self.nodos[i])
                && let Some(([a, b, c], k, dentro)) = self.fundir(self.nodos[i].a, ini, &usos)
            {
                dentro.iter().filter(|&&j| j != usize::MAX).for_each(|&j| absorbido[j - ini] = true);
                let laxo = acaba[i - ini] == p;
                let (cod, o, m) = match self.constante_de(b) {
                    Some(m) => (Cod::MulKSumaMod { laxo }, [a, a, c], m),
                    None => (Cod::MulSumaMod { laxo }, [a, b, c], 0.0),
                };
                fundidas.push((i, Abstracta { cod, d: Id::de_nodo(i), o, k, p, m }));
            }
        }
        let mut v = Vec::with_capacity(r.len());
        for i in r.filter(|i| !absorbido[i - ini]) {
            if fundidas.last().is_some_and(|f| f.0 == i) {
                v.extend(fundidas.pop().map(|f| f.1));
            } else if let Some(p) = self.modulo(&self.nodos[i]) {
                let cod = Cod::Mod { laxo: acaba[i - ini] == p };
                v.push(Abstracta { cod, d: Id::de_nodo(i), o: [self.nodos[i].a, NADIE, NADIE], k: 0.0, p, m: 0.0 });
            } else {
                self.una(i, &mut v);
            }
        }
        v
    }

    /// Si `v` es una suma de un producto, un valor y constantes, todos positivos y sin más usos.
    fn fundir(&self, v: Id, ini: usize, usos: &[u32]) -> Option<([Id; 3], f64, [usize; 8])> {
        // Una suma de más de ocho cosas no se funde.
        let (mut pend, mut quedan) = ([v; 8], 1);
        let (mut prod, mut suelto, mut k) = (None, None, 0.0);
        let (mut dentro, mut van) = ([usize::MAX; 8], 0);
        while quedan > 0 {
            quedan -= 1;
            let o = pend[quedan];
            if let Some(x) = self.constante_de(o) {
                k += x;
                continue;
            }
            match o.nodo().filter(|&j| j >= ini && usos[j - ini] == 1).map(|j| (j, self.nodos[j])) {
                Some((j, n)) if n.op == Op::Suma && self.info(n.a).min >= 0.0 && self.info(n.b).min >= 0.0 => {
                    *dentro.get_mut(van)? = j;
                    van += 1;
                    pend.get_mut(quedan..quedan + 2)?.copy_from_slice(&[n.a, n.b]);
                    quedan += 2;
                }
                Some((j, n)) if n.op == Op::Mul && prod.is_none() && self.constante_de(n.b).is_none_or(|k| k >= 0.0) => {
                    *dentro.get_mut(van)? = j;
                    van += 1;
                    prod = Some((n.a, n.b));
                }
                _ if suelto.is_none() => suelto = Some(o),
                _ => return None,
            }
        }
        let (a, b) = prod?;
        Some(([a, b, suelto?], k, dentro))
    }

    fn recto(&self, r: Range<usize>, corto: bool, cruces: &Cruces) -> Option<Recto> {
        let ins = if corto { self.instrucciones32(r.clone(), cruces) } else { self.instrucciones(r.clone()) };
        let mut fuera: Vec<Id> = ins
            .iter()
            .flat_map(|i| i.o)
            .filter(|&o| o != NADIE && self.constante_de(o).is_none() && o.nodo().is_none_or(|j| j < r.start))
            .collect();
        fuera.sort_unstable();
        fuera.dedup();
        let dejar: Vec<Id> = r.map(Id::de_nodo).filter(|i| cruces.de.contains_key(i)).collect();
        let mut rep = Reparto::default();
        let entran = fuera.iter().map(|&o| (cruces.de[&o], rep.fijar(o))).collect();
        let codigo = rep.repartir(&ins, &dejar)?;
        let salen = dejar.iter().map(|d| (rep.de[d], cruces.de[d])).collect();
        Some(Recto { codigo, entran, salen })
    }
}

enum Clase {
    F64,
    F32,
    Bucle(bucle::Repeticion),
}

/// Qué valores se guardan entre tramos y en qué hueco.
pub struct Cruces {
    pub de: Tabla<Id, usize>,
    n: usize,
}

impl Cruces {
    fn apuntar(&mut self, v: Id) {
        let n = &mut self.n;
        self.de.entry(v).or_insert_with(|| {
            *n += 1;
            *n - 1
        });
    }
}

/// Un tramo que se hace de arriba abajo.
struct Recto {
    codigo: Codigo,
    /// (valor, registro)
    entran: Vec<(usize, u16)>,
    /// (registro, valor)
    salen: Vec<(u16, usize)>,
}

impl Recto {
    fn evaluar<T: Real>(&self, n: usize, valores: &mut [Vec<f64>]) {
        const LOTE: usize = 512;
        let mut regs: Vec<Vec<T>> = self.codigo.registros(LOTE.min(n));
        for ini in (0..n).step_by(LOTE) {
            let m = LOTE.min(n - ini);
            for &(v, r) in &self.entran {
                pasar(&mut regs[r as usize][..m], &valores[v][ini..ini + m], T::de);
            }
            self.codigo.correr(&mut regs, m);
            for &(r, v) in &self.salen {
                pasar(&mut valores[v][ini..ini + m], &regs[r as usize][..m], T::a);
            }
        }
    }
}

fn pasar<A, B: Copy>(d: &mut [A], s: &[B], f: impl Fn(B) -> A) {
    for (d, &s) in d.iter_mut().zip(s) {
        *d = f(s);
    }
}

/// Un tramo f32 compacto: con pocos registros recorre las instrucciones por bloques en L1.
struct Recto32 {
    codigo: Codigo32,
    entran: Vec<(usize, u16)>,
    salen: Vec<(u16, usize)>,
}

impl Recto32 {
    fn evaluar(&self, n: usize, valores: &mut [Vec<f64>]) {
        const LOTE: usize = 8192;
        let mut regs = self.codigo.registros(LOTE.min(n));
        for ini in (0..n).step_by(LOTE) {
            let m = LOTE.min(n - ini);
            for &(v, r) in &self.entran {
                pasar(&mut regs[r as usize][..m], &valores[v][ini..ini + m], f32::de);
            }
            self.codigo.correr(&mut regs, m);
            for &(r, v) in &self.salen {
                pasar(&mut valores[v][ini..ini + m], &regs[r as usize][..m], f32::a);
            }
        }
    }
}

enum Tramo {
    F64(Recto),
    F32(Recto32),
    Bucle(Bucle),
}

pub struct Compilado {
    tramos: Vec<Tramo>,
    valores: usize,
    /// Hueco de cada salida, o su valor si es constante.
    salidas: Vec<Result<usize, f64>>,
}

impl Compilado {
    /// Tramos y cuántas instrucciones y registros lleva cada uno.
    pub fn resumen(&self) -> String {
        let v = self.tramos.iter().map(|t| match t {
            Tramo::F64(r) => format!("f64({})", r.codigo.resumen()),
            Tramo::F32(r) => format!("f32({})", r.codigo.resumen()),
            Tramo::Bucle(b) => format!("bucle({})", b.resumen()),
        });
        v.collect::<Vec<_>>().join(" ")
    }

    pub fn bucles(&self) -> usize {
        self.tramos.iter().filter(|t| matches!(t, Tramo::Bucle(_))).count()
    }

    pub fn evaluar(&self, n: usize, ent: &[Vec<f64>], sal: &mut [Vec<f64>]) {
        const LOTE: usize = 16384;
        let mut valores = vec![vec![0.0; LOTE.min(n)]; self.valores];
        for ini in (0..n).step_by(LOTE) {
            let m = LOTE.min(n - ini);
            for (v, e) in valores.iter_mut().zip(ent) {
                v[..m].copy_from_slice(&e[ini..ini + m]);
            }
            for t in &self.tramos {
                match t {
                    Tramo::F64(r) => r.evaluar::<f64>(m, &mut valores),
                    Tramo::F32(r) => r.evaluar(m, &mut valores),
                    Tramo::Bucle(b) => b.evaluar(m, &mut valores),
                }
            }
            for (s, d) in self.salidas.iter().zip(sal.iter_mut()) {
                match s {
                    Ok(v) => d[ini..ini + m].copy_from_slice(&valores[*v][..m]),
                    Err(k) => d[ini..ini + m].fill(*k),
                }
            }
        }
    }
}

#[test]
fn distancia_comparte_nodo_sin_cambiar_la_resta_con_signo() {
    let mut g = Grafo::new(&[(-2.0, 2.0); 2]);
    let (x, y) = (g.entrada(0), g.entrada(1));
    let xy = g.nodo(Op::Resta, x, y);
    let yx = g.nodo(Op::Resta, y, x);
    assert_ne!(xy, yx);
    assert_eq!(g.nodo(Op::Abs, xy, xy), g.nodo(Op::Abs, yx, yx));
}
