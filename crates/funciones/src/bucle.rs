//! Trozos de programa que se repiten: el PostScript de las funciones no tiene bucles, así que una
//! iteración se escribe copiada miles de veces.
//!
//! Cada punto va por su iteración: cuando acaba, otro ocupa su carril. Y si el estado de un punto vuelve
//! a ser, **bit a bit**, uno por el que ya pasó, lo que queda se sabe sin calcularlo: el cuerpo es una
//! función pura del estado. Los contadores (`n + 1`, quizá con condición) quedan fuera de esa
//! comparación: no influyen en nada más y lo que suman en una vuelta del ciclo lo suman en todas.

use std::ops::Range;

use crate::mezcla::Tabla;
use crate::num::Op;
use crate::ssa::{Codigo, Cruces, Grafo, Id, Nodo, Reparto};

const MINIMO: usize = 8;
const TOPE_PERIODO: usize = 1024;
/// Comparaciones de nodos como mucho para buscar repeticiones.
const TOPE_TRABAJO: usize = 200_000_000;

/// `copias` copias seguidas de `periodo` nodos desde `ini`. El bucle son todas menos la primera, que da
/// los valores iniciales.
#[derive(Debug, Clone, Copy)]
pub struct Repeticion {
    ini: usize,
    periodo: usize,
    copias: usize,
}

impl Repeticion {
    pub fn cuerpo(&self) -> Range<usize> {
        self.ini + self.periodo..self.ini + 2 * self.periodo
    }

    pub fn fin(&self) -> usize {
        self.ini + self.periodo * self.copias
    }

    /// Nodos de la primera copia cuyo valor usa la siguiente.
    pub fn llevados(&self, nodos: &[Nodo]) -> Vec<usize> {
        let antes = self.ini..self.ini + self.periodo;
        let mut v: Vec<usize> = nodos[self.cuerpo()]
            .iter()
            .flat_map(Nodo::operandos)
            .filter_map(Id::nodo)
            .filter(|j| antes.contains(j))
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }
}

/// Si el nodo j hace lo mismo que el que hay un periodo antes, con las copias empezando en `ini`.
fn sigue(nodos: &[Nodo], ini: usize, p: usize, j: usize) -> bool {
    let (x, y) = (&nodos[j - p], &nodos[j]);
    x.op == y.op
        && x.operandos().iter().zip(y.operandos()).all(|(&o, s)| match (o.nodo(), s.nodo()) {
            (Some(o), Some(s)) => (s == o && o < ini) || (s == o + p && s >= ini),
            _ => o == s,
        })
}

pub fn buscar(nodos: &[Nodo], salidas: &[Id]) -> Vec<Repeticion> {
    const VENTANA: usize = 8;
    let n = nodos.len();
    if n < MINIMO.max(VENTANA) {
        return vec![];
    }
    // Siguiente sitio donde empiezan las mismas VENTANA operaciones.
    let mut siguiente = vec![usize::MAX; n];
    let mut visto: Tabla<u64, usize> = Tabla::default();
    // Un byte por operación: caben justo VENTANA.
    let mut clave = nodos[n - VENTANA + 1..].iter().rev().fold(0u64, |c, x| (c << 8) | x.op as u64);
    for i in (0..=n - VENTANA).rev() {
        clave = (clave << 8) | nodos[i].op as u64;
        if let Some(j) = visto.insert(clave, i) {
            siguiente[i] = j;
        }
    }
    let mut ultimo_uso = vec![0usize; n];
    for (i, nodo) in nodos.iter().enumerate() {
        nodo.operandos().iter().filter_map(|o| o.nodo()).for_each(|j| ultimo_uso[j] = i);
    }
    salidas.iter().filter_map(|o| o.nodo()).for_each(|j| ultimo_uso[j] = n);

    let mut v = Vec::new();
    let mut trabajo = 0;
    let mut i = 0;
    'fuera: while i < n && trabajo < TOPE_TRABAJO {
        let mut s = siguiente[i];
        for _ in 0..VENTANA {
            if s == usize::MAX || s - i > TOPE_PERIODO {
                break;
            }
            let p = s - i;
            let mut j = s;
            while j < n && sigue(nodos, i, p, j) {
                j += 1;
            }
            trabajo += j - s + 1;
            if (j - i) / p >= MINIMO
                && let Some(r) = girar(nodos, i, p, j, &ultimo_uso)
            {
                i = r.fin();
                v.push(r);
                continue 'fuera;
            }
            s = siguiente[s];
        }
        i += 1;
    }
    v
}

/// Dónde empezar la copia para que pasen menos valores de una a otra.
fn girar(nodos: &[Nodo], ini: usize, p: usize, fin: usize, ultimo_uso: &[usize]) -> Option<Repeticion> {
    (0..p.min(256))
        .map(|g| Repeticion { ini: ini + g, periodo: p, copias: (fin - ini - g) / p })
        .filter(|r| r.copias >= 3)
        .min_by_key(|r| r.llevados(nodos).len())
        // Fuera del bucle solo se puede usar lo de la última copia.
        .filter(|r| (r.cuerpo().start..r.fin() - p).all(|j| ultimo_uso[j] < r.fin()))
}

pub struct Bucle {
    codigo: Codigo,
    veces: u32,
    /// (valor, registro) que no cambian.
    entran: Vec<(usize, u16)>,
    /// (valor inicial, registro de antes, registro de después). Primero el estado; luego los contadores.
    estado: Vec<(usize, u16, u16)>,
    contadores: usize,
    /// (registro, valor)
    salen: Vec<(u16, usize)>,
}

/// Puntos a la vez.
const ANCHO: usize = 128;
/// Iteraciones entre una comprobación y otra.
const TANDA: u32 = 8;

impl Bucle {
    pub fn new(g: &Grafo, r: Repeticion, cruces: &Cruces) -> Option<Bucle> {
        let cuerpo = r.cuerpo();
        let p = r.periodo;
        let ins = g.instrucciones(cuerpo.clone());
        let mut rep = Reparto::default();
        let mut entran = Vec::new();
        for o in g.nodos[cuerpo.clone()].iter().flat_map(Nodo::operandos) {
            let fuera = cruces.de.contains_key(&o) && o.nodo().is_none_or(|j| j < r.ini);
            if fuera && !rep.de.contains_key(&o) {
                entran.push((cruces.de[&o], rep.fijar(o)));
            }
        }
        let veces = r.copias - 1;
        let contador = |j: usize| es_contador(g, &r, j, veces);
        let (cuentan, mut llevados): (Vec<usize>, Vec<usize>) = r.llevados(&g.nodos).into_iter().partition(|&j| contador(j));
        llevados.extend(&cuentan);
        let antes: Vec<u16> = llevados.iter().map(|&j| rep.fijar(Id::de_nodo(j))).collect();
        let en_ultima = |j: usize| Id::de_nodo(j - cuerpo.start + r.fin() - p);
        let fuera: Vec<usize> = cuerpo.clone().filter(|&j| cruces.de.contains_key(&en_ultima(j))).collect();
        let dejar: Vec<Id> = llevados.iter().map(|j| j + p).chain(fuera.iter().copied()).map(Id::de_nodo).collect();
        let codigo = rep.repartir(&ins, &dejar)?;
        let estado = llevados
            .iter()
            .zip(&antes)
            .map(|(&j, &a)| (cruces.de[&Id::de_nodo(j)], a, rep.de[&Id::de_nodo(j + p)]))
            .collect();
        let salen = fuera
            .iter()
            .map(|&j| {
                // Al acabar una iteración, los registros de antes y después se cambian.
                let reg = match llevados.iter().position(|&l| l + p == j) {
                    Some(k) => antes[k],
                    None => rep.de[&Id::de_nodo(j)],
                };
                (reg, cruces.de[&en_ultima(j)])
            })
            .collect();
        Some(Bucle { codigo, veces: veces as u32, entran, estado, contadores: cuentan.len(), salen })
    }

    pub fn resumen(&self) -> String {
        let (e, c) = (self.estado.len() - self.contadores, self.contadores);
        format!("{} × {}, estado {e} y {c} contadores", self.veces, self.codigo.resumen())
    }

    pub fn evaluar(&self, n: usize, valores: &mut [Vec<f64>]) {
        let mut regs: Vec<Vec<f64>> = self.codigo.registros(ANCHO);
        let puros = self.estado.len() - self.contadores;
        // Estado guardado (algoritmo de Brent), en qué iteración y cuántas lleva y le quedan a cada uno.
        let mut marca: Vec<Vec<f64>> = vec![vec![0.0; ANCHO]; self.estado.len()];
        let mut en_marca = [0u32; ANCHO];
        let mut hechas = [0u32; ANCHO];
        let mut quedan = [0u32; ANCHO];
        let mut punto = [0usize; ANCHO];
        let mut siguiente = 0;
        let mut activos = 0;
        loop {
            while activos < ANCHO && siguiente < n {
                for &(v, r) in &self.entran {
                    regs[r as usize][activos] = valores[v][siguiente];
                }
                for (&(v, a, _), m) in self.estado.iter().zip(&mut marca) {
                    regs[a as usize][activos] = valores[v][siguiente];
                    m[activos] = valores[v][siguiente];
                }
                (en_marca[activos], hechas[activos], quedan[activos]) = (0, 0, self.veces);
                punto[activos] = siguiente;
                activos += 1;
                siguiente += 1;
            }
            if activos == 0 {
                return;
            }
            let tanda = quedan[..activos].iter().fold(TANDA, |a, &b| a.min(b));
            let ancho = activos.next_multiple_of(8);
            for _ in 0..tanda {
                self.codigo.correr(&mut regs, ancho);
                for &(_, a, d) in &self.estado {
                    regs.swap(a as usize, d as usize);
                }
            }
            for i in 0..activos {
                hechas[i] += tanda;
                quedan[i] -= tanda;
            }

            // ¿Igual que hace una iteración? ¿E igual que en la marca?
            let mut fijo = [true; ANCHO];
            let mut ciclo = [true; ANCHO];
            for (&(_, a, d), m) in self.estado[..puros].iter().zip(&marca) {
                let (ahora, antes, m) = (&regs[a as usize][..ancho], &regs[d as usize][..ancho], &m[..ancho]);
                for i in 0..ancho {
                    fijo[i] &= ahora[i].to_bits() == antes[i].to_bits();
                    ciclo[i] &= ahora[i].to_bits() == m[i].to_bits();
                }
            }
            for i in 0..activos {
                let t = if fijo[i] {
                    1
                } else if ciclo[i] {
                    hechas[i] - en_marca[i]
                } else {
                    // La marca se pone en las potencias de dos.
                    if hechas[i] >= 2 * en_marca[i].max(TANDA / 2) {
                        en_marca[i] = hechas[i];
                        for (&(_, a, _), m) in self.estado.iter().zip(&mut marca) {
                            m[i] = regs[a as usize][i];
                        }
                    }
                    continue;
                };
                // Vueltas enteras que se saltan, dejando al menos una iteración por hacer.
                if quedan[i] > t {
                    let vueltas = (quedan[i] - 1) / t;
                    for (&(_, a, d), m) in self.estado[puros..].iter().zip(&marca[puros..]) {
                        let antes = if fijo[i] { regs[d as usize][i] } else { m[i] };
                        let sube = regs[a as usize][i] - antes;
                        regs[a as usize][i] += sube * vueltas as f64;
                    }
                    quedan[i] -= vueltas * t;
                }
            }

            // Los que han acabado dejan su sitio al último.
            let mut i = 0;
            while i < activos {
                if quedan[i] > 0 {
                    i += 1;
                    continue;
                }
                for &(r, v) in &self.salen {
                    valores[v][punto[i]] = regs[r as usize][i];
                }
                activos -= 1;
                let u = activos;
                regs.iter_mut().chain(&mut marca).for_each(|r| r[i] = r[u]);
                (en_marca[i], hechas[i], quedan[i], punto[i]) = (en_marca[u], hechas[u], quedan[u], punto[u]);
            }
        }
    }
}

/// Un valor llevado `v` que solo sirve para hacer `v + k`, o `c ? v + k : v`, con todo entero.
fn es_contador(g: &Grafo, r: &Repeticion, j: usize, veces: usize) -> bool {
    let v = Id::de_nodo(j);
    let nuevo = j + r.periodo;
    let usa = |x: Id| r.cuerpo().filter(|&i| g.nodos[i].operandos().contains(&x)).collect::<Vec<_>>();
    let suma = |i: usize| {
        let n = &g.nodos[i];
        n.op == Op::Suma && n.a == v && g.constante_de(n.b).is_some_and(|k| g.acumula(v, k, veces))
    };
    match usa(v)[..] {
        [i] => i == nuevo && suma(i),
        [i, e] => {
            let n = &g.nodos[e];
            let s = Id::de_nodo(i);
            e == nuevo
                && suma(i)
                && n.op == Op::Elegir
                && n.c != v
                && n.c != s
                && ((n.a == s && n.b == v) || (n.a == v && n.b == s))
                && usa(s) == [e]
        }
        _ => false,
    }
}
