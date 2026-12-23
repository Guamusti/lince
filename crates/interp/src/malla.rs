//! Mallas de triángulos y de parches (sombreados 4 a 7).
//!
//! Los triángulos se pintan en orden, cada uno tapando a los anteriores, así que hay que saber cuál se ve
//! en cada punto: se guarda el número del último triángulo que cubre cada muestra (16 por píxel, en una
//! rejilla sesgada para que ninguna columna repita x) y al final se calcula el color de los que se ven. Se
//! recorren del último al primero: lo que cae donde ya está todo cubierto no se llega a mirar.

use std::sync::Mutex;

use funciones::Funcion;
use raster::{Caja, Capa, Matriz, Punto, Px, Reparto};
use sintaxis::{Dic, Documento, Flujo};

use crate::color::{Espacio, entero, numeros};

/// Muestras por lado de cada píxel.
const SS: usize = 4;
/// Unidades de las coordenadas enteras por muestra.
const UNIDAD: f64 = 256.0;
/// Desvío en x de las muestras de cada subfila (con 4 muestras por lado).
const DESVIO: [i32; SS] = [-96, 32, -32, 96];

#[inline(always)]
fn desvio<const S: usize>(j: i32) -> i32 {
    if S == SS { DESVIO[(j & 3) as usize] } else { 0 }
}
const TOPE_DATOS: usize = 2 << 30;
const TOPE_VERTICES: usize = 1 << 28;
const FILAS: usize = 16;
/// Triángulos que comparten una caja, para descartarlos juntos.
const GRUPO: usize = 64;
/// Lado, en muestras, de las losas de las que se sabe si ya están cubiertas del todo.
const LOSA: usize = 16;

pub enum Tris {
    Lista(Vec<[u32; 3]>),
    /// Retícula de tantos vértices por fila.
    Reticula(usize),
}

pub struct Malla {
    pos: Vec<[f32; 2]>,
    /// Componentes por vértice, seguidos.
    col: Vec<f32>,
    nc: usize,
    tris: Tris,
}

/// Un parche de Bézier bicúbico con sus cuatro colores.
pub struct Parche {
    p: [[Punto; 4]; 4],
    c: [Vec<f32>; 4],
}

pub enum Datos {
    Malla(Malla),
    Parches(Vec<Parche>, usize),
}

/// Lee campos de bits seguidos.
struct Bits<'a> {
    b: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn leer(&mut self, n: usize) -> u64 {
        let mut v = 0u64;
        let mut quedan = n;
        while quedan > 0 {
            let byte = self.b.get(self.pos / 8).copied().unwrap_or(0) as u64;
            let libres = 8 - self.pos % 8;
            let k = quedan.min(libres);
            v = v << k | (byte >> (libres - k)) & ((1 << k) - 1);
            self.pos += k;
            quedan -= k;
        }
        v
    }
    fn alinear(&mut self) {
        self.pos = self.pos.next_multiple_of(8);
    }
    fn quedan(&self) -> usize {
        (self.b.len() * 8).saturating_sub(self.pos)
    }
}

/// Cómo vienen escritos los vértices.
struct Formato {
    bc: usize,
    bk: usize,
    bf: usize,
    dec: Vec<f64>,
    nc: usize,
}

impl Formato {
    fn punto(&self, b: &mut Bits) -> Punto {
        let max = ((1u64 << self.bc) - 1) as f64;
        let mut v = |i: usize| self.dec[i] + b.leer(self.bc) as f64 * (self.dec[i + 1] - self.dec[i]) / max;
        let x = v(0);
        Punto::new(x, v(2))
    }
    fn color(&self, b: &mut Bits, sal: &mut Vec<f32>) {
        let max = ((1u64 << self.bk) - 1) as f64;
        for i in 0..self.nc {
            let (a, z) = (self.dec[4 + 2 * i], self.dec[5 + 2 * i]);
            sal.push((a + b.leer(self.bk) as f64 * (z - a) / max) as f32);
        }
    }
}

impl Datos {
    /// `nc`: componentes de color de cada vértice (1 si hay función).
    pub fn cargar(doc: &Documento, d: &Dic, flujo: &Flujo, tipo: i64, nc: usize, reparto: Reparto) -> Option<Datos> {
        let bits = |k: &[u8]| entero(doc, d, k).filter(|v| (1..=32).contains(v)).map(|v| v as usize);
        let f = Formato {
            bc: bits(b"BitsPerCoordinate")?,
            bk: bits(b"BitsPerComponent").filter(|&b| b <= 16)?,
            bf: if tipo == 5 { 0 } else { bits(b"BitsPerFlag")? },
            dec: numeros(doc, d.get(b"Decode")),
            nc,
        };
        if f.dec.len() < 4 + 2 * nc {
            return None;
        }
        let datos = doc.decodificar_entero(flujo, TOPE_DATOS).ok()?;
        match tipo {
            4 => Some(Datos::Malla(libre(&f, &datos))),
            5 => {
                let ancho = entero(doc, d, b"VerticesPerRow").filter(|v| (2..1 << 28).contains(v))? as usize;
                Some(Datos::Malla(reticula(&f, &datos, ancho, reparto)?))
            }
            _ => Some(Datos::Parches(parches(&f, &datos, tipo == 7), nc)),
        }
    }

    pub fn pintar(
        &self,
        m: &Matriz,
        marco: (usize, usize, usize, usize),
        esp: &Espacio,
        f: Option<&Funcion>,
        fino: usize,
        reparto: Reparto,
    ) -> Option<Capa> {
        let pintar = |v: &Malla| match fino {
            0 | 1 => v.pintar_con::<4>(m, marco, esp, f, reparto),
            2 => v.pintar_con::<2>(m, marco, esp, f, reparto),
            _ => v.pintar_con::<1>(m, marco, esp, f, reparto),
        };
        match self {
            Datos::Malla(v) => pintar(v),
            Datos::Parches(p, nc) => pintar(&teselar(p, *nc, m, fino.max(1), marco, reparto)),
        }
    }
}

/// Tipo 4: cada vértice dice con qué arista del triángulo anterior sigue.
fn libre(f: &Formato, datos: &[u8]) -> Malla {
    let mut b = Bits { b: datos, pos: 0 };
    let mut m = Malla { pos: vec![], col: vec![], nc: f.nc, tris: Tris::Reticula(2) };
    let mut tris: Vec<[u32; 3]> = Vec::new();
    let mut sueltos: Vec<u32> = Vec::new();
    let por = (f.bf + 2 * f.bc + f.nc * f.bk).next_multiple_of(8);
    while b.quedan() >= por && m.pos.len() < TOPE_VERTICES {
        let bandera = b.leer(f.bf) & 3;
        let p = f.punto(&mut b);
        f.color(&mut b, &mut m.col);
        b.alinear();
        let v = m.pos.len() as u32;
        m.pos.push([p.x as f32, p.y as f32]);
        // Los tres primeros de un triángulo nuevo no miran la bandera del segundo ni del tercero.
        if !sueltos.is_empty() || bandera == 0 || tris.is_empty() {
            sueltos.push(v);
            if let [a, b, c] = sueltos[..] {
                tris.push([a, b, c]);
                sueltos.clear();
            }
        } else if let Some(&[a, b, c]) = tris.last() {
            tris.push(if bandera == 1 { [b, c, v] } else { [a, c, v] });
        }
    }
    m.tris = Tris::Lista(tris);
    m
}

/// `n` ceros, que no se tocan hasta que se usan. `None` si no hay memoria.
fn ceros<T: Default + Copy>(n: usize) -> Option<Vec<T>> {
    Vec::<T>::new().try_reserve_exact(n).ok()?;
    Some(vec![T::default(); n])
}

/// Tipo 5: todos los vértices miden lo mismo, así que se leen por trozos en paralelo.
fn reticula(f: &Formato, datos: &[u8], ancho: usize, reparto: Reparto) -> Option<Malla> {
    let por = (2 * f.bc + f.nc * f.bk).div_ceil(8);
    let filas = datos.len() / por / ancho;
    let n = filas * ancho;
    if n > TOPE_VERTICES {
        return None;
    }
    let (mut pos, mut col): (Vec<[f32; 2]>, Vec<f32>) = (ceros(n)?, ceros(n * f.nc)?);
    const TROZO: usize = 1 << 16;
    {
        let trozos: Vec<_> =
            pos.chunks_mut(TROZO).zip(col.chunks_mut(TROZO * f.nc)).map(|t| Mutex::new(Some(t))).collect();
        reparto(trozos.len(), &|i| {
            let Some((pos, col)) = trozos[i].lock().ok().and_then(|mut t| t.take()) else { return };
            let ini = i * TROZO * por;
            let mut c = Vec::with_capacity(f.nc);
            let enteros = f.bc == 16 && f.bk == 8;
            let paso = [(f.dec[1] - f.dec[0]) / 65535.0, (f.dec[3] - f.dec[2]) / 65535.0];
            for (k, p) in pos.iter_mut().enumerate() {
                let v = &datos[ini + k * por..][..por];
                if enteros {
                    let x = u16::from_be_bytes([v[0], v[1]]) as f64;
                    let y = u16::from_be_bytes([v[2], v[3]]) as f64;
                    *p = [(f.dec[0] + x * paso[0]) as f32, (f.dec[2] + y * paso[1]) as f32];
                    for (j, s) in col[k * f.nc..][..f.nc].iter_mut().enumerate() {
                        let (a, z) = (f.dec[4 + 2 * j], f.dec[5 + 2 * j]);
                        *s = (a + v[4 + j] as f64 * (z - a) / 255.0) as f32;
                    }
                } else {
                    let mut b = Bits { b: v, pos: 0 };
                    let q = f.punto(&mut b);
                    *p = [q.x as f32, q.y as f32];
                    c.clear();
                    f.color(&mut b, &mut c);
                    col[k * f.nc..][..f.nc].copy_from_slice(&c);
                }
            }
        });
    }
    Some(Malla { pos, col, nc: f.nc, tris: Tris::Reticula(ancho) })
}

/// Casillas de los puntos de control en el orden en que vienen: el borde, dando la vuelta, y dentro.
const ORDEN: [(usize, usize); 16] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (1, 3),
    (2, 3),
    (3, 3),
    (3, 2),
    (3, 1),
    (3, 0),
    (2, 0),
    (1, 0),
    (1, 1),
    (1, 2),
    (2, 2),
    (2, 1),
];

/// Tipos 6 (Coons, 12 puntos) y 7 (producto tensorial, 16).
fn parches(f: &Formato, datos: &[u8], tensor: bool) -> Vec<Parche> {
    let mut b = Bits { b: datos, pos: 0 };
    let mut v: Vec<Parche> = Vec::new();
    let total = if tensor { 16 } else { 12 };
    while b.quedan() >= f.bf + 8 * f.bc {
        let bandera = b.leer(f.bf) as usize & 3;
        let mut p = [[Punto::default(); 4]; 4];
        let mut c: [Vec<f32>; 4] = Default::default();
        let mut desde = 0;
        if bandera != 0 {
            let Some(ant) = v.last() else { break };
            // La primera arista es una de las otras tres del parche anterior.
            for k in 0..4 {
                let (i, j) = ORDEN[(3 * bandera + k) % 12];
                let (s, t) = ORDEN[k];
                p[s][t] = ant.p[i][j];
            }
            c[0] = ant.c[bandera].clone();
            c[1] = ant.c[(bandera + 1) % 4].clone();
            desde = 4;
        }
        if b.quedan() < (total - desde) * 2 * f.bc + (4 - desde / 2) * f.nc * f.bk {
            break;
        }
        for &(i, j) in &ORDEN[desde..total] {
            p[i][j] = f.punto(&mut b);
        }
        for c in &mut c[desde / 2..] {
            f.color(&mut b, c);
        }
        b.alinear();
        if !tensor {
            interiores(&mut p);
        }
        v.push(Parche { p, c });
        if v.len() >= 1 << 22 {
            break;
        }
    }
    v
}

/// Los cuatro puntos interiores que hacen de un parche de Coons uno tensorial (8.7.4.5.8).
fn interiores(p: &mut [[Punto; 4]; 4]) {
    let q = *p;
    let mezcla = |t: [(f64, Punto); 8]| {
        let (x, y) = t.iter().fold((0.0, 0.0), |(x, y), (k, p)| (x + k * p.x, y + k * p.y));
        Punto::new(x / 9.0, y / 9.0)
    };
    // (i, j): el interior; (a, b): su esquina más cercana y (c, d) la opuesta.
    for (i, j) in [(1, 1), (1, 2), (2, 1), (2, 2)] {
        let (a, c) = if i == 1 { (0, 3) } else { (3, 0) };
        let (b, d) = if j == 1 { (0, 3) } else { (3, 0) };
        p[i][j] = mezcla([
            (-4.0, q[a][b]),
            (6.0, q[a][j]),
            (6.0, q[i][b]),
            (-2.0, q[a][d]),
            (-2.0, q[c][b]),
            (3.0, q[i][d]),
            (3.0, q[c][j]),
            (-1.0, q[c][d]),
        ]);
    }
}

fn bernstein(t: f64) -> [f64; 4] {
    let s = 1.0 - t;
    [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t]
}

/// Convierte los parches visibles en triángulos, más cuanto más grandes se ven.
fn teselar(
    v: &[Parche],
    nc: usize,
    m: &Matriz,
    fino: usize,
    (mx0, my0, mw, mh): (usize, usize, usize, usize),
    reparto: Reparto,
) -> Malla {
    let mut s = Malla { pos: vec![], col: vec![], nc, tris: Tris::Reticula(2) };
    let mut tris = Vec::new();
    let inv_fino = 1.0 / fino as f64;
    let (fx0, fy0, fx1, fy1) = (mx0 as f64 - 2.0, my0 as f64 - 2.0, (mx0 + mw) as f64 + 2.0, (my0 + mh) as f64 + 2.0);
    // Primero se descartan parches cuya envoltura convexa (los 16 puntos de control) queda fuera del marco.
    let mut visibles: Vec<(usize, usize)> = Vec::new();
    let mut total_v = 0usize;
    for (idx, p) in v.iter().enumerate() {
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        let q = p.p.map(|f| {
            f.map(|pt| {
                let r = m.aplicar(pt);
                x0 = x0.min(r.x);
                y0 = y0.min(r.y);
                x1 = x1.max(r.x);
                y1 = y1.max(r.y);
                r
            })
        });
        if x1 < fx0 || x0 > fx1 || y1 < fy0 || y0 > fy1 {
            continue;
        }
        let largo = |a: Punto, b: Punto| (a.x - b.x).hypot(a.y - b.y);
        let mut l = 0.0f64;
        for i in 0..4 {
            l = l.max((0..3).map(|j| largo(q[i][j], q[i][j + 1])).sum());
            l = l.max((0..3).map(|j| largo(q[j][i], q[j + 1][i])).sum());
        }
        let n = ((l * inv_fino).min(1e6).sqrt() * 2.0).ceil().clamp(2.0, 96.0) as usize;
        if total_v + (n + 1) * (n + 1) > TOPE_VERTICES {
            break;
        }
        total_v += (n + 1) * (n + 1);
        visibles.push((idx, n));
    }
    let evaluar_parche = |p: &Parche, n: usize, pos: &mut Vec<[f32; 2]>, col: &mut Vec<f32>| {
        let bts: Vec<[f64; 4]> = (0..=n).map(|j| bernstein(j as f64 / n as f64)).collect();
        for (i, bu) in bts.iter().enumerate() {
            let u = i as f64 / n as f64;
            // Factorización de la superficie tensorial en u: 4 puntos en vez de 16 por cada j.
            let cur: [(f64, f64); 4] = std::array::from_fn(|b| {
                let (mut cx, mut cy) = (0.0, 0.0);
                for a in 0..4 {
                    cx += bu[a] * p.p[a][b].x;
                    cy += bu[a] * p.p[a][b].y;
                }
                (cx, cy)
            });
            for (j, bt) in bts.iter().enumerate() {
                let t = j as f64 / n as f64;
                let x = bt[0] * cur[0].0 + bt[1] * cur[1].0 + bt[2] * cur[2].0 + bt[3] * cur[3].0;
                let y = bt[0] * cur[0].1 + bt[1] * cur[1].1 + bt[2] * cur[2].1 + bt[3] * cur[3].1;
                pos.push([x as f32, y as f32]);
                let k = [(1.0 - u) * (1.0 - t), (1.0 - u) * t, u * t, u * (1.0 - t)].map(|v| v as f32);
                col.extend((0..nc).map(|c| (0..4).map(|e| k[e] * p.c[e][c]).sum::<f32>()));
            }
        }
    };
    if visibles.len() >= 64 {
        const LOTE: usize = 32;
        type Bloque = (Vec<[f32; 2]>, Vec<f32>);
        let bloques: Vec<Mutex<Bloque>> =
            (0..visibles.len().div_ceil(LOTE)).map(|_| Mutex::new((Vec::new(), Vec::new()))).collect();
        reparto(bloques.len(), &|b| {
            let ini = b * LOTE;
            let fin = (ini + LOTE).min(visibles.len());
            let (mut pos, mut col) = (Vec::new(), Vec::new());
            for &(idx, n) in &visibles[ini..fin] {
                evaluar_parche(&v[idx], n, &mut pos, &mut col);
            }
            if let Ok(mut g) = bloques[b].lock() {
                *g = (pos, col);
            }
        });
        s.pos.reserve(total_v);
        s.col.reserve(total_v * nc);
        for b in bloques {
            if let Ok((pos, col)) = b.into_inner() {
                s.pos.extend_from_slice(&pos);
                s.col.extend_from_slice(&col);
            }
        }
    } else {
        s.pos.reserve(total_v);
        s.col.reserve(total_v * nc);
        for &(idx, n) in &visibles {
            evaluar_parche(&v[idx], n, &mut s.pos, &mut s.col);
        }
    }
    let mut base = 0u32;
    for &(_, n) in &visibles {
        let w = n as u32 + 1;
        for i in 0..n as u32 {
            for j in 0..n as u32 {
                let a = base + i * w + j;
                tris.push([a, a + 1, a + w]);
                tris.push([a + 1, a + w + 1, a + w]);
            }
        }
        base += w * w;
    }
    s.tris = Tris::Lista(tris);
    s
}

impl Malla {
    fn num_tris(&self) -> usize {
        match &self.tris {
            Tris::Lista(t) => t.len(),
            Tris::Reticula(a) => (self.pos.len() / a).saturating_sub(1) * (a - 1) * 2,
        }
    }

    #[inline]
    fn tri(&self, i: usize) -> [usize; 3] {
        match &self.tris {
            Tris::Lista(t) => t[i].map(|v| v as usize),
            Tris::Reticula(ancho) => {
                let c = i / 2;
                let v = c / (ancho - 1) * ancho + c % (ancho - 1);
                if i.is_multiple_of(2) { [v, v + 1, v + ancho] } else { [v + 1, v + ancho + 1, v + ancho] }
            }
        }
    }

    /// Recorre los triángulos `ini..fin` sin dividir en cada uno cuando la malla es una retícula.
    #[inline]
    fn recorrer(&self, ini: usize, fin: usize, mut f: impl FnMut(usize, [usize; 3])) {
        match &self.tris {
            Tris::Lista(t) => {
                for (k, tri) in t[ini..fin].iter().enumerate() {
                    f(ini + k, tri.map(|v| v as usize));
                }
            }
            &Tris::Reticula(ancho) => {
                let cols = ancho - 1;
                let c0 = ini / 2;
                let (mut fila, mut col) = (c0 / cols, c0 % cols);
                let mut k = ini;
                while k < fin {
                    let v = fila * ancho + col;
                    if k.is_multiple_of(2) {
                        f(k, [v, v + 1, v + ancho]);
                        k += 1;
                        if k < fin {
                            f(k, [v + 1, v + ancho + 1, v + ancho]);
                            k += 1;
                        }
                    } else {
                        f(k, [v + 1, v + ancho + 1, v + ancho]);
                        k += 1;
                    }
                    col += 1;
                    if col == cols {
                        col = 0;
                        fila += 1;
                    }
                }
            }
        }
    }

    /// Dibuja la malla en un marco de píxeles (x0, y0, ancho, alto) con `S × S` muestras por píxel.
    fn pintar_con<const S: usize>(
        &self,
        m: &Matriz,
        (x0, y0, ancho, alto): (usize, usize, usize, usize),
        esp: &Espacio,
        f: Option<&Funcion>,
        reparto: Reparto,
    ) -> Option<Capa> {
        // Solo lo que toca la malla.
        const TROZO: usize = 1 << 16;
        let nada = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
        let cajas: Vec<Mutex<[f32; 4]>> = self.pos.chunks(TROZO).map(|_| Mutex::new(nada)).collect();
        reparto(cajas.len(), &|i| {
            let trozo = &self.pos[i * TROZO..self.pos.len().min((i + 1) * TROZO)];
            let c = trozo.iter().fold(nada, |c, p| [c[0].min(p[0]), c[1].min(p[1]), c[2].max(p[0]), c[3].max(p[1])]);
            if let Ok(mut s) = cajas[i].lock() {
                *s = c;
            }
        });
        let cajas = cajas.into_iter().filter_map(|c| c.into_inner().ok());
        let c = cajas.fold(nada, |c, d| [c[0].min(d[0]), c[1].min(d[1]), c[2].max(d[2]), c[3].max(d[3])]);
        let c = c.map(f64::from);
        let c = Caja::new(c[0], c[1], c[2], c[3]).por(m);
        let corta = |a: f64, b: f64, ini: usize, n: usize| {
            let (i, f) = (ini as f64, (ini + n) as f64);
            let a = (a.floor() - 1.0).clamp(i, f) as usize;
            (a, ((b.ceil() + 1.0).clamp(i, f) as usize).saturating_sub(a))
        };
        let ((x0, ancho), (y0, alto)) = (corta(c.x0, c.x1, x0, ancho), corta(c.y0, c.y1, y0, alto));
        let mut capa = Capa::new(x0, y0, ancho, alto)?;
        let n = self.num_tris();
        if n == 0 || ancho == 0 || alto == 0 {
            return Some(capa);
        }
        // Vértices en enteros: con las mismas coordenadas a los dos lados, las aristas casan.
        let mut pos: Vec<[i32; 2]> = ceros(self.pos.len())?;
        {
            let k = S as f64 * UNIDAD;
            let fijo = |v: f64| (v * k).round().clamp(-(1 << 29) as f64, (1 << 29) as f64) as i32;
            let trozos: Vec<_> = pos.chunks_mut(TROZO).map(Mutex::new).collect();
            reparto(trozos.len(), &|i| {
                let Ok(mut t) = trozos[i].lock() else { return };
                for (p, q) in t.iter_mut().zip(&self.pos[i * TROZO..]) {
                    let q = m.aplicar(Punto::new(q[0] as f64, q[1] as f64));
                    *p = [fijo(q.x - x0 as f64), fijo(q.y - y0 as f64)];
                }
            });
        }
        // Qué grupos de triángulos tocan cada banda.
        let por_fila = S as i32 * UNIDAD as i32;
        let mut cajas = vec![Zona::NADA; n.div_ceil(GRUPO)];
        {
            const T: usize = 1024;
            let trozos: Vec<_> = cajas.chunks_mut(T).map(Mutex::new).collect();
            reparto(trozos.len(), &|i| {
                let Ok(mut t) = trozos[i].lock() else { return };
                for (g, c) in t.iter_mut().enumerate() {
                    let ini = (i * T + g) * GRUPO;
                    let fin = (ini + GRUPO).min(n);
                    self.recorrer(ini, fin, |_, v| {
                        v.iter().for_each(|&v| c.meter(pos[v]));
                    });
                }
            });
        }
        let libres: Mutex<Vec<Vec<u32>>> = Mutex::new(Vec::new());
        let trozos: Vec<_> = capa.px.chunks_mut(FILAS * ancho).map(Mutex::new).collect();
        reparto(trozos.len(), &|b| {
            let Ok(mut px) = trozos[b].lock() else { return };
            let filas = px.len() / ancho;
            let w = ancho * S;
            let largo = w * filas * S;
            let mut quien = libres.lock().ok().and_then(|mut v| v.pop()).unwrap_or_default();
            quien.clear();
            quien.resize(largo, 0);
            let y0 = (b * FILAS) as i32 * por_fila;
            let y1 = y0 + filas as i32 * por_fila;
            let mut losas = Losas::new(w, filas * S);
            let mut tris = [[0; 3]; GRUPO];
            for (g, c) in cajas.iter().enumerate().rev() {
                if c.y1 < y0 || c.y0 >= y1 {
                    continue;
                }
                let zona = losas.zona(c, y0);
                if losas.llena(&zona) {
                    continue;
                }
                let ini = g * GRUPO;
                let fin = (ini + GRUPO).min(n);
                self.recorrer(ini, fin, |k, v| tris[k - ini] = v);
                for (k, v) in tris[..fin - ini].iter().enumerate().rev() {
                    let t = v.map(|v| [pos[v][0], pos[v][1] - y0]);
                    marcar::<S>(t, w as i32, (filas * S) as i32, &mut quien, (ini + k) as u32 + 1);
                }
                losas.repasar(&zona, &quien);
                if losas.quedan == 0 {
                    break;
                }
            }
            self.colorear::<S>(&pos, y0, &quien, &mut px, ancho, esp, f);
            if let Ok(mut v) = libres.lock() {
                v.push(quien);
            }
        });
        drop(trozos);
        Some(capa)
    }

    /// Promedia el color de las muestras de cada píxel.
    #[allow(clippy::too_many_arguments)]
    fn colorear<const S: usize>(
        &self,
        pos: &[[i32; 2]],
        y0: i32,
        quien: &[u32],
        px: &mut [Px],
        ancho: usize,
        esp: &Espacio,
        f: Option<&Funcion>,
    ) {
        let w = ancho * S;
        let nc = self.nc;
        let directo = f.is_none() && esp.es_lineal();
        let mut comps: Vec<Vec<f64>> = vec![vec![]; nc];
        // (columna x, peso en submuestras): 1 por muestra suelta o S*S si todo el píxel cae en un solo triángulo.
        let mut duenos: Vec<(u32, u8)> = Vec::new();
        let (mut sal, mut cols) = (Vec::new(), Vec::new());
        for (y, fila) in px.chunks_exact_mut(ancho).enumerate() {
            comps.iter_mut().for_each(Vec::clear);
            duenos.clear();
            for (x, p) in fila.iter_mut().enumerate() {
                if directo {
                    // Dentro de un triángulo el color es lineal: sus muestras suman lo que la de su centro
                    // tantas veces como sean.
                    let mut suma = [0.0f32; 4];
                    let mut hay = 0;
                    let mut m: [[u32; S]; S] = std::array::from_fn(|j| {
                        std::array::from_fn(|i| quien[(y * S + j) * w + x * S + i])
                    });
                    while let Some(q) = m.as_flattened().iter().copied().find(|&q| q != 0) {
                        let (mut n, mut sx, mut sy) = (0, 0, 0);
                        for (j, m) in m.iter_mut().enumerate() {
                            for (i, m) in m.iter_mut().enumerate() {
                                if *m == q {
                                    *m = 0;
                                    n += 1;
                                    sx += (i * 256) as i32 + 128 + desvio::<S>(j as i32);
                                    sy += (j * 256) as i32 + 128;
                                }
                            }
                        }
                        hay += n;
                        let n = n as f32;
                        let v = self.tri(q as usize - 1);
                        let (x0, y1) = ((x * S * 256) as i32, (y * S * 256) as i32 + y0);
                        let k = pesos(v.map(|v| {
                            [(pos[v][0] - x0) as f32 - sx as f32 / n, (pos[v][1] - y1) as f32 - sy as f32 / n]
                        }));
                        for (i, s) in suma[..nc.min(4)].iter_mut().enumerate() {
                            *s += n * (0..3).map(|e| k[e] * self.col[v[e] * nc + i]).sum::<f32>();
                        }
                    }
                    if hay > 0 {
                        let k = 1.0 / (S * S) as f32;
                        let a = hay as f32 * k;
                        let s = suma.map(|v| (v * k).clamp(0.0, a));
                        *p = if nc == 1 { [s[0], s[0], s[0], a] } else { [s[0], s[1], s[2], a] };
                    }
                    continue;
                }
                // Si todas las muestras del píxel pertenecen al mismo triángulo, basta evaluar una vez en su centro.
                let q0 = quien[(y * S) * w + x * S];
                let todo_igual = S > 1
                    && q0 != 0
                    && (0..S).all(|j| (0..S).all(|i| quien[(y * S + j) * w + x * S + i] == q0));
                if todo_igual {
                    let v = self.tri(q0 as usize - 1);
                    let sx = (x * S * 256 + S * 128) as f32;
                    let sy = (y * S * 256 + S * 128) as f32;
                    let k = pesos(v.map(|v| [pos[v][0] as f32 - sx, (pos[v][1] - y0) as f32 - sy]));
                    let comp = |i: usize| (0..3).map(|e| k[e] * self.col[v[e] * nc + i]).sum::<f32>();
                    for (i, s) in comps.iter_mut().enumerate() {
                        s.push(comp(i) as f64);
                    }
                    duenos.push((x as u32, (S * S) as u8));
                    continue;
                }
                for j in 0..S {
                    for i in 0..S {
                        let q = quien[(y * S + j) * w + x * S + i];
                        if q == 0 {
                            continue;
                        }
                        let v = self.tri(q as usize - 1);
                        let sx = ((x * S + i) as i32 * 256 + 128 + desvio::<S>(j as i32)) as f32;
                        let sy = ((y * S + j) as i32 * 256 + 128) as f32;
                        let k = pesos(v.map(|v| [pos[v][0] as f32 - sx, (pos[v][1] - y0) as f32 - sy]));
                        let comp = |i: usize| (0..3).map(|e| k[e] * self.col[v[e] * nc + i]).sum::<f32>();
                        for (i, s) in comps.iter_mut().enumerate() {
                            s.push(comp(i) as f64);
                        }
                        duenos.push((x as u32, 1));
                    }
                }
            }
            if duenos.is_empty() {
                continue;
            }
            let c = match f {
                Some(f) => {
                    f.evaluar(duenos.len(), &comps, &mut sal);
                    &sal
                }
                None => &comps,
            };
            cols.clear();
            cols.resize(duenos.len(), [0.0; 4]);
            esp.rgb_lote(c, &mut cols);
            let inv_ss = 1.0 / (S * S) as f32;
            for (&(x, peso), c) in duenos.iter().zip(&cols) {
                let k = peso as f32 * inv_ss;
                for (s, c) in fila[x as usize].iter_mut().zip(c) {
                    *s += c * k;
                }
            }
        }
    }
}

/// Caja de un grupo de triángulos, en unidades.
#[derive(Clone, Copy)]
struct Zona {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl Zona {
    const NADA: Zona = Zona { x0: i32::MAX, y0: i32::MAX, x1: i32::MIN, y1: i32::MIN };

    #[inline]
    fn meter(&mut self, [x, y]: [i32; 2]) {
        self.x0 = self.x0.min(x);
        self.y0 = self.y0.min(y);
        self.x1 = self.x1.max(x);
        self.y1 = self.y1.max(y);
    }
}

/// Qué partes de una banda están ya cubiertas del todo.
struct Losas {
    /// Muestras de ancho y de alto, y losas por fila.
    ancho: usize,
    alto: usize,
    cols: usize,
    llenas: Vec<bool>,
    quedan: usize,
}

impl Losas {
    fn new(ancho: usize, alto: usize) -> Losas {
        let cols = ancho.div_ceil(LOSA);
        let n = cols * alto.div_ceil(LOSA);
        Losas { ancho, alto, cols, llenas: vec![false; n], quedan: n }
    }

    /// Las losas (columnas y filas) que puede tocar una caja. `y0`: dónde empieza la banda.
    fn zona(&self, c: &Zona, y0: i32) -> [usize; 4] {
        // Una muestra de más a cada lado, por el desvío de las subfilas.
        let i = |v: i32, n: usize| ((v >> 8).max(0) as usize).min(n);
        let (x0, x1) = (i(c.x0 - 256, self.ancho), i(c.x1 + 256, self.ancho - 1) + 1);
        let (y0, y1) = (i(c.y0 - y0 - 256, self.alto), i(c.y1 - y0 + 256, self.alto - 1) + 1);
        [x0 / LOSA, x1.div_ceil(LOSA), y0 / LOSA, y1.div_ceil(LOSA)]
    }

    fn llena(&self, &[x0, x1, y0, y1]: &[usize; 4]) -> bool {
        (y0..y1).all(|y| (x0..x1).all(|x| self.llenas[y * self.cols + x]))
    }

    /// Mira cuáles de esas se han llenado.
    fn repasar(&mut self, &[x0, x1, y0, y1]: &[usize; 4], quien: &[u32]) {
        if x1.saturating_sub(x0) * y1.saturating_sub(y0) > 32 {
            return; // un grupo muy grande: ya lo mirarán otros
        }
        for y in y0..y1 {
            for x in x0..x1 {
                let k = y * self.cols + x;
                if self.llenas[k] {
                    continue;
                }
                let (a, b) = (x * LOSA, ((x + 1) * LOSA).min(self.ancho));
                let filas = y * LOSA..((y + 1) * LOSA).min(self.alto);
                if filas.clone().all(|f| quien[f * self.ancho + a..f * self.ancho + b].iter().all(|&q| q != 0)) {
                    self.llenas[k] = true;
                    self.quedan -= 1;
                }
            }
        }
    }
}

/// Lo que pesa cada vértice de un triángulo en el origen.
#[inline(always)]
fn pesos([a, b, c]: [[f32; 2]; 3]) -> [f32; 3] {
    let k = [cruz(b, c), cruz(c, a), cruz(a, b)];
    let t = 1.0 / (k[0] + k[1] + k[2]);
    if t.is_finite() { k.map(|k| k * t) } else { [1.0, 0.0, 0.0] }
}

fn cruz(a: [f32; 2], b: [f32; 2]) -> f32 {
    a[0] * b[1] - a[1] * b[0]
}

/// Apunta el triángulo en las muestras que cubre y aún no son de otro, con la regla de arriba-izquierda para que una arista
/// compartida no deje huecos ni repita.
#[inline]
fn marcar<const S: usize>(t: [[i32; 2]; 3], ancho: i32, alto: i32, quien: &mut [u32], marca: u32) {
    let [a, mut b, mut c] = t;
    let (y0, y1) = (a[1].min(b[1]).min(c[1]), a[1].max(b[1]).max(c[1]));
    // Subfilas cuyo centro (·256 + 128) cae dentro.
    let (j0, j1) = (((y0 + 127) >> 8).max(0), ((y1 - 128) >> 8).min(alto - 1));
    if j0 > j1 {
        return;
    }
    let (x0, x1) = (a[0].min(b[0]).min(c[0]), a[0].max(b[0]).max(c[0]));
    if x1 < 0 || x0 >= ancho * 256 {
        return;
    }
    let area = (b[0] - a[0]) as i64 * (c[1] - a[1]) as i64 - (b[1] - a[1]) as i64 * (c[0] - a[0]) as i64;
    if area == 0 {
        return;
    }
    if area < 0 {
        std::mem::swap(&mut b, &mut c);
    }
    // e(x, y) = dx·(y − py) − dy·(x − px), positivo por dentro.
    let arista = |p: [i32; 2], q: [i32; 2]| {
        let (dx, dy) = ((q[0] - p[0]) as i64, (q[1] - p[1]) as i64);
        let dentro = dy < 0 || (dy == 0 && dx > 0);
        (dx, dy, -dx * p[1] as i64 + dy * p[0] as i64 - !dentro as i64)
    };
    let e = [arista(a, b), arista(b, c), arista(c, a)];
    // En uno pequeño todo cabe en 32 bits, contando desde una esquina de su caja.
    let chico = x1 - x0 < 1 << 13 && y1 - y0 < 1 << 13;
    for j in j0..=j1 {
        let d = 128 + desvio::<S>(j);
        let (i0, i1) = (((x0 - d + 255) >> 8).max(0), ((x1 - d) >> 8).min(ancho - 1));
        if i0 > i1 {
            continue;
        }
        let (x, y) = ((i0 * 256 + d) as i64, (j * 256 + 128) as i64);
        let mut v = e.map(|(dx, dy, k)| dx * y - dy * x + k);
        let fila = &mut quien[(j * ancho + i0) as usize..=(j * ancho + i1) as usize];
        if chico {
            let v = v.map(|v| v as i32);
            let p = e.map(|e| e.1 as i32 * 256);
            for (i, q) in fila.iter_mut().enumerate() {
                let i = i as i32;
                let s = (v[0] - p[0] * i) | (v[1] - p[1] * i) | (v[2] - p[2] * i);
                *q = if (s >= 0) & (*q == 0) { marca } else { *q };
            }
            continue;
        }
        for q in fila {
            if (v[0] | v[1] | v[2]) >= 0 && *q == 0 {
                *q = marca;
            }
            for (v, e) in v.iter_mut().zip(&e) {
                *v -= e.1 * 256;
            }
        }
    }
}
