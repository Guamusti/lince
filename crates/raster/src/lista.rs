//! Lista de dibujo: lo que hay que pintar, ya en píxeles, para que cada banda lo pinte por su cuenta.

use std::sync::{Arc, Mutex, OnceLock};

use crate::banda::Reparto;
use crate::simple::vueltas;
use crate::tabla::Tabla;
use crate::{Caja, Matriz, Mezcla, Px, Punto, Regla, Trayecto};

/// Colores que cambian de píxel a píxel: sombreados, imágenes, texturas.
pub trait Pintor: Send + Sync {
    /// Color (sin premultiplicar) y alfa de los píxeles `x0..x0 + sal.len()` de la fila `y`.
    fn fila(&self, x0: usize, y: usize, sal: &mut [Px]);

    /// Color de un rectángulo `ancho × alto` desde `(x0, y0)`, fila a fila. Quien evalúa funciones
    /// costosas puede calcular el bloque entero de golpe.
    fn bloque(&self, x0: usize, y0: usize, ancho: usize, alto: usize, sal: &mut [Px]) {
        for f in 0..alto {
            self.fila(x0, y0 + f, &mut sal[f * ancho..(f + 1) * ancho]);
        }
    }
}

/// Máscara suave: un factor por píxel.
#[derive(Debug, Default)]
pub struct Mascara {
    pub x0: usize,
    pub y0: usize,
    pub ancho: usize,
    pub alto: usize,
    pub v: Vec<f32>,
    /// Valor fuera de la ventana.
    pub fuera: f32,
}

impl Mascara {
    #[inline]
    pub fn en(&self, x: usize, y: usize) -> f32 {
        if x >= self.x0 && y >= self.y0 && x - self.x0 < self.ancho && y - self.y0 < self.alto {
            self.v[(y - self.y0) * self.ancho + x - self.x0]
        } else {
            self.fuera
        }
    }
}

/// Lo que se sale del caso normal de color liso.
#[derive(Clone, Default)]
pub struct Extra {
    pub pintor: Option<Arc<dyn Pintor>>,
    pub mezcla: Mezcla,
    pub mascara: Option<Arc<Mascara>>,
}

#[derive(Clone)]
pub struct Tinta {
    pub rgb: [f32; 3],
    pub alfa: f32,
    pub extra: Option<Arc<Extra>>,
}

impl Tinta {
    pub fn lisa(rgb: [f32; 3], alfa: f32) -> Self {
        Self { rgb, alfa, extra: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Forma {
    /// Rectángulo alineado con los ejes: cuatro puntos en orden.
    Rect,
    /// Un solo subpath convexo.
    Convexa,
    General,
}

/// Un path guardado en la lista.
#[derive(Debug, Clone, Copy)]
pub struct Geo {
    pub sub0: u32,
    pub sub1: u32,
    pub pt0: u32,
    pub regla: Regla,
    pub forma: Forma,
    pub caja: Caja,
}

/// Contenido de un grupo de transparencia.
pub struct Grupo {
    pub lista: Lista,
    /// Lo ya pintado, si el grupo era tan grande que se fue pintando por el camino.
    pub capa: Option<Capa>,
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
    pub alfa: f32,
    pub mezcla: Mezcla,
    pub mascara: Option<Arc<Mascara>>,
    /// Aislado: no ve el fondo. Si no lo está y dentro hay modos de fusión, los aplica sobre él.
    pub aislado: bool,
}

/// Tablas de una celda, por la parte lineal de la matriz. Cada una se calcula una vez, aunque la pidan varios
/// hilos.
#[derive(Default)]
pub struct Tablas(pub(crate) Mutex<Vec<([u64; 4], EnTabla)>>);
pub(crate) type EnTabla = Arc<OnceLock<Option<Arc<Tabla>>>>;

/// Celda de un patrón de mosaico, en su propio espacio.
pub struct Celda {
    pub lista: Lista,
    pub caja: Caja,
    pub paso: (f64, f64),
    /// Si lo que se dibuja se sale de la caja y hay que recortarlo.
    pub recortar: bool,
    pub media: OnceLock<Px>,
    /// Tabulada para las últimas matrices con que se ha pintado.
    pub tablas: Tablas,
}

pub struct RellenoPatron {
    pub geo: Geo,
    pub celda: Arc<Celda>,
    /// Del espacio de la celda al de la lista.
    pub m: Matriz,
    pub alfa: f32,
}

pub enum Op {
    Guardar,
    Restaurar,
    Recortar(Geo),
    Pintar(Geo, Tinta),
    /// Discos de menos de un píxel, cada uno una pintura aparte: rango en `discos`, y radio.
    Discos(u32, u32, f32, Tinta),
    /// Pinturas que caben en un píxel, cada una aparte: rango en `motas`.
    Motas(u32, u32, Tinta),
    Grupo(Box<Grupo>),
    Patron(Box<RellenoPatron>),
}

/// Algo que cae entero en un píxel: cuál, y qué parte de él cubre.
#[derive(Debug, Clone, Copy)]
pub struct Mota {
    pub x: u32,
    pub y: u32,
    pub cubre: f32,
}

#[derive(Default)]
pub struct Lista {
    pub ops: Vec<Op>,
    pub pts: Vec<Punto>,
    pub fines: Vec<u32>,
    /// Por cada uno de `fines`, sus vueltas si va marcado como simple. Lo que falte, 0.
    pub vueltas: Vec<i8>,
    pub discos: Vec<[f32; 2]>,
    pub motas: Vec<Mota>,
    /// Si contiene algo atado a los píxeles (grupos, texturas): no se puede repetir transformada.
    pub fija: bool,
    /// Si algún modo de fusión no es Normal.
    pub funde: bool,
    /// Bytes de lo que cuelga de las operaciones (listas y capas de los grupos).
    pub anidado: usize,
    /// Paths que quizá sean simples y aún no se han mirado: primer punto, y primer y último de sus `fines`.
    pub dudosos: Vec<[u32; 3]>,
}

/// Puntos que mira cada hilo de una vez en [`Lista::mirar`].
const LOTE: usize = 1 << 16;
/// Con tantos puntos perdidos en paths que no eran simples (menos los que sí) se deja de mirar: donde abundan,
/// como en los trazos con uniones redondas, la prueba cuesta más de lo que ahorra. Los que no se miran devuelven
/// un poco de crédito, así que se vuelve a probar de vez en cuando. El dibujo es el mismo.
const TOPE_PERDIDO: usize = 1 << 13;

/// Puntos de un path hasta los que se mira si es simple.
const TOPE_SIMPLE: usize = 1 << 14;

/// Si los puntos forman un polígono convexo (o degenerado sin cruces).
pub(crate) fn es_convexo(p: &[Punto]) -> bool {
    let n = p.len();
    if n < 3 {
        return true;
    }
    let mut signo = 0.0f64;
    let (mut cx, mut cy) = (0, 0); // cambios de sentido en x y en y
    let (mut ux, mut uy) = (0.0f64, 0.0f64);
    let (mut px, mut py) = (0.0f64, 0.0f64); // primer sentido
    let mut ant = Punto::new(p[0].x - p[n - 1].x, p[0].y - p[n - 1].y);
    for (i, &a) in p.iter().enumerate() {
        let q = p.get(i + 1).copied().unwrap_or(p[0]);
        let d = Punto::new(q.x - a.x, q.y - a.y);
        if d.x == 0.0 && d.y == 0.0 {
            continue;
        }
        let z = ant.x * d.y - ant.y * d.x;
        if z != 0.0 {
            if signo * z < 0.0 {
                return false;
            }
            signo = z;
        } else if ant.x * d.x + ant.y * d.y < 0.0 && n > 2 && signo == 0.0 && i > 0 {
            // Media vuelta sin área: puede plegarse varias veces.
            return false;
        }
        if d.x != 0.0 {
            if ux * d.x < 0.0 {
                cx += 1;
            }
            if px == 0.0 {
                px = d.x;
            }
            ux = d.x;
        }
        if d.y != 0.0 {
            if uy * d.y < 0.0 {
                cy += 1;
            }
            if py == 0.0 {
                py = d.y;
            }
            uy = d.y;
        }
        ant = d;
    }
    cx += (ux * px < 0.0) as i32;
    cy += (uy * py < 0.0) as i32;
    cx <= 2 && cy <= 2
}

pub(crate) fn es_rect(p: &[Punto]) -> bool {
    let p = if p.len() == 5 && p[0] == p[4] { &p[..4] } else { p };
    p.len() == 4
        && ((p[0].x == p[1].x && p[1].y == p[2].y && p[2].x == p[3].x && p[3].y == p[0].y)
            || (p[0].y == p[1].y && p[1].x == p[2].x && p[2].y == p[3].y && p[3].x == p[0].x))
}

impl Lista {
    /// Guarda un cuadrilátero convexo ya validado (p. ej. un segmento trazado).
    #[inline]
    pub fn geo_cuadrilatero(&mut self, pts: [Punto; 4], regla: Regla) -> Geo {
        let mut caja = Caja::VACIA;
        for &p in &pts {
            caja.meter(p);
        }
        let (pt0, sub0) = (self.pts.len(), self.fines.len());
        self.pts.extend_from_slice(&pts);
        self.fines.push(self.pts.len() as u32);
        let forma = if es_rect(&pts) { Forma::Rect } else { Forma::Convexa };
        Geo { sub0: sub0 as u32, sub1: self.fines.len() as u32, pt0: pt0 as u32, regla, forma, caja }
    }

    /// Guarda un path. `None` si no tiene área posible o no es finito.
    pub fn geo(&mut self, t: &Trayecto, regla: Regla) -> Option<Geo> {
        self.geo_subs(t, 0..t.subs.len(), regla)
    }

    /// Guarda algunos subpaths de un path.
    pub fn geo_subs(&mut self, t: &Trayecto, subs: std::ops::Range<usize>, regla: Regla) -> Option<Geo> {
        let mut caja = Caja::VACIA;
        let (pt0, sub0) = (self.pts.len(), self.fines.len());
        let mut utiles = 0;
        for (k, &(i, f, _)) in t.subs[subs.clone()].iter().enumerate() {
            if f - i < 3 {
                continue;
            }
            for &p in &t.puntos[i..f] {
                if !p.es_finito() {
                    self.pts.truncate(pt0);
                    self.fines.truncate(sub0);
                    self.vueltas.truncate(sub0);
                    return None;
                }
                caja.meter(p);
            }
            self.pts.extend_from_slice(&t.puntos[i..f]);
            let v = t.vueltas(subs.start + k);
            if v != 0 {
                self.vueltas.resize(self.fines.len(), 0);
                self.vueltas.push(v);
            }
            self.fines.push(self.pts.len() as u32);
            utiles += 1;
        }
        if utiles == 0 {
            return None;
        }
        let forma = if utiles == 1 {
            let p = &self.pts[pt0..];
            if es_rect(p) {
                self.pts.truncate(pt0 + 4);
                self.fines[sub0] = self.pts.len() as u32;
                Forma::Rect
            } else if es_convexo(p) {
                Forma::Convexa
            } else {
                Forma::General
            }
        } else {
            Forma::General
        };
        if forma == Forma::General && self.vueltas.len() <= sub0 && self.pts.len() - pt0 <= TOPE_SIMPLE {
            self.dudosos.push([pt0 as u32, sub0 as u32, self.fines.len() as u32]);
        }
        Some(Geo { sub0: sub0 as u32, sub1: self.fines.len() as u32, pt0: pt0 as u32, regla, forma, caja })
    }

    /// Busca los paths simples: lo que no se cruza ni se solapa se suma sin más. Hay que llamarla antes de
    /// pintar; sin ella se pinta lo mismo, más despacio.
    pub fn mirar(&mut self, reparto: Reparto) {
        let dudosos = std::mem::take(&mut self.dudosos);
        let mut lotes = Vec::new();
        let (mut ini, mut n) = (0, 0);
        for (i, d) in dudosos.iter().enumerate() {
            n += self.fines[d[2] as usize - 1] as usize - d[0] as usize;
            if n >= LOTE || i + 1 == dudosos.len() {
                lotes.push((&dudosos[ini..=i], Mutex::new(Vec::new())));
                (ini, n) = (i + 1, 0);
            }
        }
        let uno = |i: usize| {
            let (lote, sal) = &lotes[i];
            let v = self.mirar_lote(lote);
            if let Ok(mut s) = sal.lock() {
                *s = v;
            }
        };
        match lotes.len() {
            0 => return,
            1 => uno(0),
            n => reparto(n, &uno),
        }
        for (_, sal) in lotes {
            for (sub0, sub1, v) in sal.into_inner().unwrap_or_default() {
                if self.vueltas.len() < sub1 {
                    self.vueltas.resize(sub1, 0);
                }
                self.vueltas[sub0..sub1].fill(v);
            }
        }
    }

    fn mirar_lote(&self, lote: &[[u32; 3]]) -> Vec<(usize, usize, i8)> {
        let mut sal = Vec::new();
        let mut perdido = 0usize;
        for &[pt0, sub0, sub1] in lote {
            let (mut ini, sub0, sub1) = (pt0 as usize, sub0 as usize, sub1 as usize);
            let n = self.fines[sub1 - 1] as usize - ini;
            if perdido >= TOPE_PERDIDO {
                perdido -= n / 32;
                continue;
            }
            let v = vueltas(
                n,
                self.fines[sub0..sub1].iter().map(|&f| {
                    let s = &self.pts[ini..f as usize];
                    ini = f as usize;
                    s
                }),
            );
            if v != 0 {
                sal.push((sub0, sub1, v));
                perdido = perdido.saturating_sub(n);
            } else {
                perdido += n;
            }
        }
        sal
    }

    pub fn subs<'a>(&'a self, g: &Geo) -> impl Iterator<Item = &'a [Punto]> + use<'a> {
        let mut ini = g.pt0 as usize;
        self.fines[g.sub0 as usize..g.sub1 as usize].iter().map(move |&f| {
            let s = &self.pts[ini..f as usize];
            ini = f as usize;
            s
        })
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// Bytes que ocupa, más o menos.
    pub fn peso(&self) -> usize {
        self.ops.len() * size_of::<Op>() + self.pts.len() * 16 + self.fines.len() * 4 + (self.discos.len() + self.dudosos.len() + self.motas.len()) * 12 + self.anidado
    }

    pub fn vaciar(&mut self) {
        self.ops.clear();
        self.pts.clear();
        self.fines.clear();
        self.vueltas.clear();
        self.discos.clear();
        self.motas.clear();
        self.dudosos.clear();
        self.anidado = 0;
    }
}

/// Un rectángulo de píxeles RGBA premultiplicados.
#[derive(Clone)]
pub struct Capa {
    pub x0: usize,
    pub y0: usize,
    pub ancho: usize,
    pub alto: usize,
    pub px: Vec<Px>,
}

impl Capa {
    /// Una capa transparente. `None` si no hay memoria.
    pub fn new(x0: usize, y0: usize, ancho: usize, alto: usize) -> Option<Capa> {
        let n = ancho.checked_mul(alto)?;
        let mut px = Vec::new();
        px.try_reserve_exact(n).ok()?;
        px.resize(n, [0.0; 4]);
        Some(Capa { x0, y0, ancho, alto, px })
    }
}
