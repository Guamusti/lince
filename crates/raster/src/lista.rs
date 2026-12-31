//! Lista de dibujo: lo que hay que pintar, ya en píxeles, para que cada banda lo pinte por su cuenta.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

static SIG_SELLO: AtomicU64 = AtomicU64::new(1);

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
    /// Desplazamiento de bits para llevar las coordenadas del lienzo a las de la máscara (0 si es 1:1; 1 o 2 en grupos finos).
    pub shift: u32,
}

impl Mascara {
    #[inline]
    pub fn en(&self, x: usize, y: usize) -> f32 {
        let (x, y) = (x >> self.shift, y >> self.shift);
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
    /// De un polígono convexo, sus puntos más alto y más bajo.
    pub cimas: [u32; 2],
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
    /// Cuántas veces más finos que los de la página son, en cada eje, los píxeles de `lista` y `capa`.
    pub fino: usize,
    /// Índice por bandas de `lista`, calculado la primera vez que se dibuja el grupo.
    pub indice: OnceLock<Option<crate::banda::Indice>>,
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
    /// Glifos ya rasterizados (cobertura 0..=255): rango en `estampas`, caja total y tinta.
    Glifos(u32, u32, Caja, Tinta),
    Grupo(Box<Grupo>),
    Patron(Box<RellenoPatron>),
}

/// Cada máscara se calcula una sola vez, aunque varias bandas la necesiten a la vez.
/// El inicializador se libera en cuanto termina y no retiene el contorno entre páginas.
type CalculoGlifo = Box<dyn FnOnce() -> Option<Box<[u8]>> + Send + Sync>;

/// Cobertura analítica (0..=255) de un glifo, relativa a su posición entera.
#[derive(Debug)]
pub struct GlifoRaster {
    pub ox: i16,
    pub oy: i16,
    pub ancho: u16,
    pub alto: u16,
    pub cob: LazyLock<Option<Box<[u8]>>, CalculoGlifo>,
}

/// Una instancia de un [`GlifoRaster`] colocada en `(x, y)` enteros de la página.
#[derive(Debug, Clone, Copy)]
pub struct Estampa {
    pub x: i32,
    pub y: i32,
    pub mascara: u32,
}

/// Algo que cae entero en un píxel: cuál, qué parte de él cubre y (si es un rectángulo) su caja 8×8 subpíxel.
#[derive(Debug, Clone, Copy)]
pub struct Mota {
    pub x: u32,
    pub y: u32,
    pub cubre: f32,
    /// Bit 15 = válida; bits 0..3 = x0, 3..6 = dx-1, 6..9 = y0, 9..12 = dy-1 en octavos de píxel.
    pub sub: u16,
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
    /// Máscaras de glifos compartidas e instancias colocadas en la lista.
    pub mascaras: Vec<Arc<GlifoRaster>>,
    pub estampas: Vec<Estampa>,
    /// Identificador único de la generación actual de `mascaras` (0 mientras está vacía).
    pub sello: u64,
    /// Si contiene algo atado a los píxeles (grupos, texturas): no se puede repetir transformada.
    pub fija: bool,
    /// Si algún modo de fusión no es Normal.
    pub funde: bool,
    /// Lista de un grupo *knockout*: cada pintura sustituye a las anteriores en vez de componerse con ellas.
    pub golpe: bool,
    /// Bytes de lo que cuelga de las operaciones (listas y capas de los grupos).
    pub anidado: usize,
    /// Paths que quizá sean simples: el primero de sus `fines`, en orden, y sus vueltas cuando se miran.
    pub dudosos: Vec<(Geo, OnceLock<i8>)>,
}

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

/// Los índices de los puntos más alto y más bajo.
fn cimas(p: &[Punto]) -> [u32; 2] {
    let (mut a, mut b) = (0, 0);
    for (i, q) in p.iter().enumerate() {
        if q.y < p[a].y {
            a = i;
        }
        if q.y > p[b].y {
            b = i;
        }
    }
    [a as u32, b as u32]
}

pub(crate) fn es_rect(p: &[Punto]) -> bool {
    let p = if p.len() == 5 && p[0] == p[4] { &p[..4] } else { p };
    p.len() == 4
        && ((p[0].x == p[1].x && p[1].y == p[2].y && p[2].x == p[3].x && p[3].y == p[0].y)
            || (p[0].y == p[1].y && p[1].x == p[2].x && p[2].y == p[3].y && p[3].x == p[0].x))
}

impl Lista {
    /// Registra una máscara de glifo en esta lista y devuelve su índice.
    #[inline]
    pub fn agregar_mascara(&mut self, g: Arc<GlifoRaster>) -> u32 {
        if self.sello == 0 {
            self.sello = SIG_SELLO.fetch_add(1, Ordering::Relaxed);
        }
        let idx = self.mascaras.len() as u32;
        self.mascaras.push(g);
        idx
    }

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
        Geo { sub0: sub0 as u32, sub1: self.fines.len() as u32, pt0: pt0 as u32, regla, forma, caja, cimas: cimas(&pts) }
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
        let cimas = if forma == Forma::Convexa { cimas(&self.pts[pt0..]) } else { [0; 2] };
        let g = Geo { sub0: sub0 as u32, sub1: self.fines.len() as u32, pt0: pt0 as u32, regla, forma, caja, cimas };
        if forma == Forma::General && self.vueltas.len() <= sub0 && self.pts.len() - pt0 <= TOPE_SIMPLE {
            self.dudosos.push((g, OnceLock::new()));
        }
        Some(g)
    }

    /// Las vueltas de un path entero si es simple (lo que no se cruza ni se solapa se suma sin más), y 0 si no.
    /// `None` si sus subpaths ya vienen marcados, o no, en `vueltas`. Se mira la primera vez que se pinta: así lo
    /// hace el hilo que lo necesita.
    pub fn duda(&self, g: &Geo) -> Option<i8> {
        let i = self.dudosos.binary_search_by_key(&g.sub0, |d| d.0.sub0).ok()?;
        Some(self.resolver(i))
    }

    /// Cuántos paths están por mirar o se han mirado así.
    pub fn dudosos(&self) -> usize {
        self.dudosos.len()
    }

    pub fn puntos_dudosos(&self, i: usize) -> usize {
        let g = &self.dudosos[i].0;
        self.fines[g.sub1 as usize - 1] as usize - g.pt0 as usize
    }

    /// Mira uno de ellos, si nadie lo ha hecho ya.
    pub fn resolver(&self, i: usize) -> i8 {
        let (g, v) = &self.dudosos[i];
        *v.get_or_init(|| vueltas(self.puntos_dudosos(i), self.subs(g)))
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

    /// Mueve las operaciones desde `desde` al final de `dst`, copiando sus geometrías, estampas y motas.
    /// Solo se usa cuando un objeto de texto opaco pasa a translúcido a mitad de un `BT..ET` con `/TK true`.
    pub fn extraer_cola(&mut self, desde: usize, dst: &mut Lista) {
        if desde >= self.ops.len() {
            return;
        }
        let copiar_geo = |src: &Lista, dst: &mut Lista, g: Geo| -> Geo {
            let sub0 = dst.fines.len() as u32;
            let pt0 = dst.pts.len() as u32;
            let mut p_ini = g.pt0 as usize;
            let mut tiene_vueltas = false;
            for s in g.sub0 as usize..g.sub1 as usize {
                let p_fin = src.fines[s] as usize;
                dst.pts.extend_from_slice(&src.pts[p_ini..p_fin]);
                dst.fines.push(dst.pts.len() as u32);
                let v = src.vueltas.get(s).copied().unwrap_or(0);
                if v != 0 {
                    tiene_vueltas = true;
                }
                p_ini = p_fin;
            }
            if tiene_vueltas {
                if dst.vueltas.len() < sub0 as usize {
                    dst.vueltas.resize(sub0 as usize, 0);
                }
                for s in g.sub0 as usize..g.sub1 as usize {
                    dst.vueltas.push(src.vueltas.get(s).copied().unwrap_or(0));
                }
            }
            let sub1 = dst.fines.len() as u32;
            Geo { sub0, sub1, pt0, regla: g.regla, forma: g.forma, caja: g.caja, cimas: g.cimas }
        };
        let ops: Vec<Op> = self.ops.drain(desde..).collect();
        for op in ops {
            match op {
                Op::Guardar => dst.ops.push(Op::Guardar),
                Op::Restaurar => dst.ops.push(Op::Restaurar),
                Op::Recortar(g) => {
                    let ng = copiar_geo(self, dst, g);
                    dst.ops.push(Op::Recortar(ng));
                }
                Op::Pintar(g, t) => {
                    if let Some(ex) = &t.extra {
                        dst.funde |= ex.mezcla != Mezcla::Normal;
                    }
                    let ng = copiar_geo(self, dst, g);
                    dst.ops.push(Op::Pintar(ng, t));
                }
                Op::Glifos(i, f, caja, t) => {
                    let ni = dst.estampas.len() as u32;
                    for est in &self.estampas[i as usize..f as usize] {
                        let m = dst.agregar_mascara(self.mascaras[est.mascara as usize].clone());
                        dst.estampas.push(Estampa { x: est.x, y: est.y, mascara: m });
                    }
                    let nf = dst.estampas.len() as u32;
                    dst.ops.push(Op::Glifos(ni, nf, caja, t));
                }
                Op::Motas(i, f, t) => {
                    let ni = dst.motas.len() as u32;
                    dst.motas.extend_from_slice(&self.motas[i as usize..f as usize]);
                    let nf = dst.motas.len() as u32;
                    dst.ops.push(Op::Motas(ni, nf, t));
                }
                Op::Discos(i, f, r, t) => {
                    let ni = dst.discos.len() as u32;
                    dst.discos.extend_from_slice(&self.discos[i as usize..f as usize]);
                    let nf = dst.discos.len() as u32;
                    dst.ops.push(Op::Discos(ni, nf, r, t));
                }
                Op::Patron(mut p) => {
                    p.geo = copiar_geo(self, dst, p.geo);
                    dst.ops.push(Op::Patron(p));
                }
                Op::Grupo(g) => {
                    dst.funde |= g.mezcla != Mezcla::Normal || (!g.aislado && g.lista.funde);
                    dst.anidado += g.lista.peso() + g.capa.as_ref().map_or(0, |c| c.px.len() * 16);
                    dst.ops.push(Op::Grupo(g));
                }
            }
        }
    }

    /// Bytes que ocupa, más o menos.
    pub fn peso(&self) -> usize {
        self.ops.len() * size_of::<Op>()
            + self.pts.len() * 16
            + self.fines.len() * 4
            + (self.discos.len() + self.motas.len() + self.estampas.len()) * 12
            + self.mascaras.len() * size_of::<Arc<GlifoRaster>>()
            + self.dudosos.len() * size_of::<(Geo, OnceLock<i8>)>()
            + self.anidado
    }

    /// Bytes que tiene reservados, aunque esté vacía.
    pub fn reservado(&self) -> usize {
        self.ops.capacity() * size_of::<Op>()
            + self.pts.capacity() * size_of::<Punto>()
            + self.fines.capacity() * 4
            + self.vueltas.capacity()
            + self.discos.capacity() * 8
            + self.motas.capacity() * size_of::<Mota>()
            + self.estampas.capacity() * size_of::<Estampa>()
            + self.mascaras.capacity() * size_of::<Arc<GlifoRaster>>()
            + self.dudosos.capacity() * size_of::<(Geo, OnceLock<i8>)>()
    }

    pub fn vaciar(&mut self) {
        self.ops.clear();
        self.pts.clear();
        self.fines.clear();
        self.vueltas.clear();
        self.discos.clear();
        self.motas.clear();
        self.mascaras.clear();
        self.estampas.clear();
        self.sello = 0;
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
        // Se prueba si cabe y se pide ya a cero: así cada hilo estrena la memoria de lo que pinta.
        Vec::<Px>::new().try_reserve_exact(n).ok()?;
        Some(Capa { x0, y0, ancho, alto, px: vec![[0.0; 4]; n] })
    }
}
