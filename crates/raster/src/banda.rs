//! Pinta una lista de dibujo en una banda de filas, y reparte las bandas entre los hilos.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use crate::cobertura::{Escaner, Trecho};
use crate::costuras::{TipoTiras, descarta, plan_costuras};
use crate::lista::{Capa, Celda, EnTabla, Extra, Forma, Geo, Grupo, Lista, Mota, Op, Pintor, RellenoPatron, Tinta};
use crate::mezcla::{Mezcla, Px, componer, desmultiplicar, normal};
use crate::recorte::{Corte, Libres, Nivel, Tmp};
use crate::tabla::{Rejilla, Tabla, Tabulado};
use crate::{Caja, Matriz, Punto, Regla};

/// Reparte `n` tareas independientes; vuelve cuando han terminado todas.
pub type Reparto<'a> = &'a (dyn Fn(usize, &(dyn Fn(usize) + Sync)) + 'a);

/// Filas por banda.
const FILAS: usize = 16;
/// Muestras por lado de cada píxel al pintar mosaicos pequeños: las piezas de una celda se tapan unas
/// a otras, y componer coberturas parciales dejaría ver el fondo por las juntas.
const SS: usize = 4;
/// Celdas proyectadas a menos de estos píxeles (de la banda en la que se pinta, casi siempre la
/// sobremuestreada) se sustituyen por su color medio.
const CELDA_MIN: f64 = 1.0;
/// Celdas proyectadas a más de esto se pintan sin sobremuestrear.
const CELDA_GRANDE: f64 = 64.0;
/// Celdas dibujadas una a una por relleno y banda, como mucho.
const TOPE_CELDAS: f64 = 4e6;
/// Con al menos estas celdas pequeñas en un relleno, se tabula una y se leen de ahí todas.
const TABLA_MIN: f64 = 8.0;
/// Tablas que guarda una celda.
const TOPE_TABLAS: usize = 8;
/// Un color liso opaco sobre al menos estos píxeles se deja pendiente.
const PEND_MIN: usize = 16;
/// Lado de las losetas de un tramo pendiente, en bits; más en las bandas muy anchas.
const LOSETA: u32 = 4;
/// Lado al que se dibuja una celda para calcular su color medio.
const LADO_MEDIA: usize = 240;
/// Filas de la página que se pintan a la vez en un grupo de píxeles más finos.
const FILAS_FINAS: usize = 4;

/// Memoria de trabajo de un hilo.
#[derive(Default)]
pub struct Taller {
    esc: Escaner,
    corte: Corte,
    libres: Libres,
    tmp: Tmp,
    colores: Vec<Px>,
    intervalos: Vec<(f64, f64)>,
    tinta_tiras: Vec<f32>,
    rgba_tiras: Vec<Px>,
    motas_acc: Vec<(u64, f32)>,
    motas_tocados: Vec<usize>,
    pares: Vec<(u32, u32)>,
    /// Los píxeles de la banda, si no son de una capa.
    px: Vec<Px>,
    /// Tramos pendientes reutilizados entre bandas para evitar reservas por banda.
    pend: Vec<Option<Pend>>,
    /// Los de los grupos que ya se han compuesto.
    sueltos: Vec<Vec<Px>>,
    /// Profundidad de cálculo de medias de celdas anidadas (evita recursión profunda en patrones diminutos).
    prof_media: u8,
    /// Profundidad actual de patrones anidados y llamadas profundas acumuladas en el relleno en curso.
    prof_patron: u16,
    patrones_profundos: u32,
}

/// Un tramo de un color que aún no se ha escrito del todo.
#[derive(Clone, Copy)]
struct Pend {
    a: u32,
    b: u32,
    c: Px,
    /// Las losetas de la fila que ya están en `px`, una por bit.
    hechas: u64,
}

impl Pend {
    fn new(a: usize, b: usize, c: [f32; 3]) -> Pend {
        Pend { a: a as u32, b: b as u32, c: [c[0], c[1], c[2], 1.0], hechas: 0 }
    }

    /// Lo que hay en el píxel `x`, si no está en `px`.
    #[inline]
    fn en(&self, x: usize, loseta: u32) -> Option<Px> {
        (x >= self.a as usize && x < self.b as usize && self.hechas >> (x >> loseta) & 1 == 0).then_some(self.c)
    }
}

/// Un bit por cada loseta que tocan los píxeles `a..b`, que no están vacíos.
#[inline]
fn losetas(a: usize, b: usize, loseta: u32) -> u64 {
    (!0 << (a >> loseta)) & (!0 >> (63 - ((b - 1) >> loseta)))
}

/// Cómo se compone cada pintura con las anteriores.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Modo {
    Normal,
    /// Grupo *knockout*: se compone con lo que había al empezar el grupo y, donde cubre, borra lo anterior.
    Golpe,
    /// Solo se quiere saber qué se cubre, sin contar opacidades.
    Forma,
}

struct Banda<'a> {
    /// Origen en píxeles del dispositivo.
    x0: usize,
    y0: usize,
    ancho: usize,
    alto: usize,
    px: &'a mut [Px],
    /// Lo que hay debajo de un grupo no aislado.
    fondo: Option<Vec<Px>>,
    /// Un tramo opaco y liso por fila que aún no se ha escrito: si otro lo tapa, no hace falta. Cuando se pinta
    /// encima de una parte, se escriben solo las losetas que toca.
    pend: Vec<Option<Pend>>,
    /// Una loseta son `1 << loseta` píxeles: las de una fila caben en 64 bits.
    loseta: u32,
    /// Un color opaco que tapa todo lo que se ve de la banda y aún no se ha escrito. Mientras lo hay, no hay
    /// tramos en `pend`.
    lleno: Option<[f32; 3]>,
    niveles: Vec<Nivel>,
    prof: u32,
    modo: Modo,
    /// Ya sobremuestreada.
    fina: bool,
    /// Factor de sobremuestreo activo respecto a los píxeles de la página (1, 2 o 4).
    escala_fina: usize,
}

impl<'a> Banda<'a> {
    fn new(x0: usize, y0: usize, ancho: usize, alto: usize, px: &'a mut [Px]) -> Self {
        Self::con_pendientes(x0, y0, ancho, alto, px, vec![None; alto])
    }

    /// Vacía, sin que haga falta que `px` lo esté.
    fn vacia(x0: usize, y0: usize, ancho: usize, alto: usize, px: &'a mut [Px]) -> Self {
        Self::vacia_con(x0, y0, ancho, alto, px, Vec::new())
    }

    /// Vacía reutilizando la memoria de `pend`.
    fn vacia_con(
        x0: usize,
        y0: usize,
        ancho: usize,
        alto: usize,
        px: &'a mut [Px],
        mut pend: Vec<Option<Pend>>,
    ) -> Self {
        let vacio = Some(Pend { c: [0.0; 4], ..Pend::new(0, ancho, [0.0; 3]) });
        pend.clear();
        pend.resize(alto, vacio);
        Self::con_pendientes(x0, y0, ancho, alto, px, pend)
    }

    fn con_pendientes(x0: usize, y0: usize, ancho: usize, alto: usize, px: &'a mut [Px], pend: Vec<Option<Pend>>) -> Self {
        let mut loseta = LOSETA;
        while ancho > 64 << loseta {
            loseta += 1;
        }
        Banda {
            x0,
            y0,
            ancho,
            alto,
            px,
            fondo: None,
            pend,
            loseta,
            lleno: None,
            niveles: vec![],
            prof: 0,
            modo: Modo::Normal,
            fina: false,
            escala_fina: 1,
        }
    }

    /// Ventana en la que se puede pintar.
    fn ventana(&self) -> (usize, usize, usize, usize) {
        self.niveles.last().map_or((0, 0, self.ancho, self.alto), |n| {
            if n.vivas == 0 { (0, 0, 0, 0) } else { (n.x0, n.y0, n.x1, n.y1) }
        })
    }

    /// Parte de la ventana que toca una caja en píxeles de la banda.
    fn dentro(&self, c: &Caja) -> Option<(usize, usize, usize, usize)> {
        let (x0, y0, x1, y1) = self.ventana();
        let a = c.x0.floor().max(x0 as f64);
        let b = c.y0.floor().max(y0 as f64);
        let d = c.x1.ceil().min(x1 as f64);
        let e = c.y1.ceil().min(y1 as f64);
        (a < d && b < e).then_some((a as usize, b as usize, d as usize, e as usize))
    }

    #[inline]
    fn filas(&self, y: usize) -> (usize, usize) {
        self.niveles.last().map_or((0, self.ancho), |n| if y >= n.y0 && y < n.y1 { n.filas[y - n.y0] } else { (0, 0) })
    }

    /// Escribe todo lo pendiente de una fila.
    #[inline]
    fn volcar(&mut self, y: usize) {
        self.volcar_en(y, 0, self.ancho);
        self.pend[y] = None;
    }

    /// Escribe lo pendiente en los píxeles `a..b` de una fila, para pintar encima.
    #[inline]
    fn volcar_en(&mut self, y: usize, a: usize, b: usize) {
        let Some(p) = &mut self.pend[y] else { return };
        let faltan = if a < b { losetas(a, b, self.loseta) & !p.hechas } else { 0 };
        if faltan != 0 {
            p.hechas |= faltan;
            let p = *p;
            escribir(&mut self.px[y * self.ancho..][..self.ancho], &p, faltan, self.loseta);
        }
    }

    /// Deja pendiente un color opaco en todo lo que se ve.
    fn cubrir(&mut self, c: [f32; 3]) {
        if self.lleno.is_none() {
            for y in 0..self.alto {
                if let Some(p) = self.pend[y] {
                    let (e0, e1) = self.filas(y);
                    if (p.a as usize) < e0 || p.b as usize > e1 {
                        self.volcar(y);
                    }
                    self.pend[y] = None;
                }
            }
        }
        self.lleno = Some(c);
    }

    /// Pasa a `pend` lo que haya dejado [`Banda::cubrir`]. Desde entonces lo visible solo puede haber menguado.
    #[inline]
    fn asentar(&mut self) {
        if let Some(c) = self.lleno.take() {
            for y in 0..self.alto {
                let (a, b) = self.filas(y);
                if a < b {
                    self.pend[y] = Some(Pend::new(a, b, c));
                }
            }
        }
    }

    /// Compone en un píxel de un grupo especial algo que lo cubre en parte (`f`) con opacidad `a`.
    #[cold]
    fn especial(&mut self, i: usize, c: [f32; 3], f: f32, a: f32, mezcla: Mezcla) {
        let p = &mut self.px[i];
        if self.modo == Modo::Forma {
            return normal(p, [0.0; 3], f);
        }
        let mut s = [0.0; 4];
        componer(&mut s, c, a, mezcla, self.fondo.as_ref().map(|v| v[i]));
        *p = std::array::from_fn(|k| p[k] + (s[k] - p[k]) * f);
    }

    /// Un tramo de cobertura constante.
    fn tramo(&mut self, t: &mut Taller, y: usize, a: usize, b: usize, c: f32, tinta: &Tinta) {
        if tinta.extra.is_none() {
            return self.tramo_liso(y, a, b, c, tinta);
        }
        let (e0, e1) = self.filas(y);
        let (a, b) = (a.max(e0), b.min(e1));
        if a >= b || c <= 0.0 {
            return;
        }
        self.volcar_en(y, a, b);
        self.colorear(t, y, a, b, |_| c, tinta);
    }

    /// Lo mismo para color liso (sin `Extra`).
    #[inline]
    fn tramo_liso(&mut self, y: usize, a: usize, b: usize, c: f32, tinta: &Tinta) {
        let (e0, e1) = self.filas(y);
        let (a, b) = (a.max(e0), b.min(e1));
        if a >= b || c <= 0.0 {
            return;
        }
        if c >= 1.0 && tinta.alfa >= 1.0 {
            let nuevo = Pend::new(a, b, tinta.rgb);
            if let Some(p) = &mut self.pend[y]
                && !(a <= p.a as usize && b >= p.b as usize)
            {
                if 2 * (b - a) < (p.b - p.a) as usize {
                    // Mucho más corto que lo pendiente: se escribe encima. De lo que tapa entero no hace falta nada.
                    let dentro = (a.next_multiple_of(1 << self.loseta), b >> self.loseta << self.loseta);
                    if dentro.0 < dentro.1 {
                        p.hechas |= losetas(dentro.0, dentro.1, self.loseta);
                    }
                    self.volcar_en(y, a, b);
                    self.px[y * self.ancho..][a..b].fill(nuevo.c);
                    return;
                }
                self.volcar(y);
            }
            if b - a >= PEND_MIN {
                self.pend[y] = Some(nuevo);
            } else {
                self.pend[y] = None;
                self.px[y * self.ancho..][a..b].fill(nuevo.c);
            }
            return;
        }
        self.volcar_en(y, a, b);
        let i0 = y * self.ancho;
        if self.modo != Modo::Normal {
            return (a..b).for_each(|x| self.especial(i0 + x, tinta.rgb, c, tinta.alfa, Mezcla::Normal));
        }
        self.px[i0 + a..i0 + b].iter_mut().for_each(|p| normal(p, tinta.rgb, c * tinta.alfa));
    }

    /// Coberturas píxel a píxel desde `x` para color liso (sin `Extra`, no usa `Taller`).
    #[inline]
    fn fila_lisa(&mut self, y: usize, x: usize, cob: &[f32], rgb: [f32; 3], alfa: f32) {
        let (e0, e1) = self.filas(y);
        let (a, b) = (x.max(e0), (x + cob.len()).min(e1));
        if a >= b {
            return;
        }
        self.volcar_en(y, a, b);
        let i0 = y * self.ancho;
        if self.modo != Modo::Normal {
            return (a..b).for_each(|i| self.especial(i0 + i, rgb, cob[i - x], alfa, Mezcla::Normal));
        }
        for (p, &c) in self.px[i0 + a..i0 + b].iter_mut().zip(&cob[a - x..b - x]) {
            // Sin mirar si es 0, que no cambia nada: en los bordes no se acierta qué toca.
            normal(p, rgb, c * alfa);
        }
    }

    /// Coberturas píxel a píxel desde `x`.
    #[inline]
    fn fila(&mut self, t: &mut Taller, y: usize, x: usize, cob: &[f32], tinta: &Tinta) {
        let (e0, e1) = self.filas(y);
        let (a, b) = (x.max(e0), (x + cob.len()).min(e1));
        if a >= b {
            return;
        }
        self.volcar_en(y, a, b);
        self.colorear(t, y, a, b, |i| cob[i - x], tinta);
    }

    #[inline]
    fn colorear(&mut self, t: &mut Taller, y: usize, a: usize, b: usize, cob: impl Fn(usize) -> f32, tinta: &Tinta) {
        let i0 = y * self.ancho;
        let Some(ex) = tinta.extra.as_deref() else {
            if self.modo != Modo::Normal {
                return (a..b).for_each(|x| self.especial(i0 + x, tinta.rgb, cob(x), tinta.alfa, Mezcla::Normal));
            }
            for (x, p) in self.px[i0 + a..i0 + b].iter_mut().enumerate() {
                let c = cob(a + x);
                if c > 0.0 {
                    normal(p, tinta.rgb, c * tinta.alfa);
                }
            }
            return;
        };
        let (dx, dy) = (self.x0, self.y0 + y);
        let Some(p) = &ex.pintor else {
            let rgb = tinta.rgb;
            for x in a..b {
                if self.modo != Modo::Normal {
                    let m = ex.mascara.as_ref().map_or(1.0, |m| m.en(dx + x, dy));
                    self.especial(i0 + x, rgb, cob(x), tinta.alfa * m, ex.mezcla);
                    continue;
                }
                let mut al = cob(x) * tinta.alfa;
                if al <= 0.0 {
                    continue;
                }
                if let Some(m) = &ex.mascara {
                    al *= m.en(dx + x, dy);
                }
                let f = self.fondo.as_ref().map(|f| f[i0 + x]);
                componer(&mut self.px[i0 + x], rgb, al, ex.mezcla, f);
            }
            return;
        };
        let len = b - a;
        if t.colores.len() < len {
            t.colores.resize(len, [0.0; 4]);
        }
        p.fila(dx + a, dy, &mut t.colores[..len]);
        for x in a..b {
            let q = t.colores[x - a];
            if self.modo != Modo::Normal {
                if q[3] > 0.0 {
                    let m = ex.mascara.as_ref().map_or(1.0, |m| m.en(dx + x, dy));
                    self.especial(i0 + x, [q[0], q[1], q[2]], cob(x), tinta.alfa * q[3] * m, ex.mezcla);
                }
                continue;
            }
            let mut al = cob(x) * tinta.alfa * q[3];
            if al <= 0.0 {
                continue;
            }
            if let Some(m) = &ex.mascara {
                al *= m.en(dx + x, dy);
            }
            let f = self.fondo.as_ref().map(|f| f[i0 + x]);
            componer(&mut self.px[i0 + x], [q[0], q[1], q[2]], al, ex.mezcla, f);
        }
    }

    fn caja_de(&self, g: &Geo, m: Option<&Matriz>) -> Caja {
        let c = m.map_or(g.caja, |m| g.caja.por(m));
        Caja::new(c.x0 - self.x0 as f64, c.y0 - self.y0 as f64, c.x1 - self.x0 as f64, c.y1 - self.y0 as f64)
    }

    /// El rectángulo de un path, en píxeles de la banda, si sigue alineado con los ejes.
    fn rect(&self, lista: &Lista, g: &Geo, m: Option<&Matriz>) -> Option<Caja> {
        if g.forma != Forma::Rect || m.is_some_and(|m| !((m.b == 0.0 && m.c == 0.0) || (m.a == 0.0 && m.d == 0.0))) {
            return None;
        }
        let mut c = g.caja;
        if let Some(m) = m {
            c = Caja::VACIA;
            for k in [0, 2] {
                c.meter(m.aplicar(lista.pts[g.pt0 as usize + k]));
            }
        }
        Some(Caja::new(c.x0 - self.x0 as f64, c.y0 - self.y0 as f64, c.x1 - self.x0 as f64, c.y1 - self.y0 as f64))
    }

    /// Comprueba de forma exacta si un rectángulo transformado por `m` contiene íntegramente la ventana `v`.
    /// Por convexidad de la imagen afín de un rectángulo, basta comprobar las cuatro esquinas en el espacio
    /// original con un margen de seguridad para el redondeo de `m.inversa()`.
    fn rect_contiene_ventana(&self, g: &Geo, m: Option<&Matriz>, v: (usize, usize, usize, usize)) -> bool {
        if g.forma != Forma::Rect {
            return false;
        }
        let Some(m) = m else { return false };
        if v.0 >= v.2 || v.1 >= v.3 {
            return true;
        }
        let det = m.det().abs();
        let escala = (m.a * m.d).abs() + (m.b * m.c).abs();
        const ERROR: f64 = 32.0 * f64::EPSILON;
        if !det.is_normal() || det <= ERROR * escala || !m.es_finita() {
            return false;
        }
        let Some(inv) = m.inversa() else { return false };
        // Acotar antes de cancelar los productos de la traslación y del determinante.
        // El extremo superior domina las cuatro esquinas (coordenadas sin signo).
        let sx = (self.x0 + v.2) as f64 + m.e.abs();
        let sy = (self.y0 + v.3) as f64 + m.f.abs();
        let margen = |lado: f64, a: f64, b: f64| {
            1e-9 * lado.max(1.0)
                + ERROR * (a.abs() * sx + b.abs() * sy + escala * lado) / det
                + f64::MIN_POSITIVE / det
        };
        let tol_x = margen(g.caja.x0.abs().max(g.caja.x1.abs()), m.d, m.c);
        let tol_y = margen(g.caja.y0.abs().max(g.caja.y1.abs()), m.b, m.a);
        let (x0, x1) = (g.caja.x0 + tol_x, g.caja.x1 - tol_x);
        let (y0, y1) = (g.caja.y0 + tol_y, g.caja.y1 - tol_y);
        if !(x0 < x1 && y0 < y1) {
            return false;
        }
        let (vx0, vy0) = ((self.x0 + v.0) as f64, (self.y0 + v.1) as f64);
        let (vx1, vy1) = ((self.x0 + v.2) as f64, (self.y0 + v.3) as f64);
        for (px, py) in [(vx0, vy0), (vx1, vy0), (vx1, vy1), (vx0, vy1)] {
            let q = inv.aplicar(Punto::new(px, py));
            if !(q.x >= x0 && q.x <= x1 && q.y >= y0 && q.y <= y1) {
                return false;
            }
        }
        true
    }

    /// Carga en el escáner las aristas de un path, relativas a la ventana `v`. `marcas`: si los subpaths
    /// marcados como simples van aparte.
    fn cargar(
        &self,
        esc: &mut Escaner,
        lista: &Lista,
        g: &Geo,
        m: Option<&Matriz>,
        v: (usize, usize, usize, usize),
        marcas: bool,
    ) {
        esc.limpiar();
        let (ox, oy) = ((self.x0 + v.0) as f64, (self.y0 + v.1) as f64);
        let alto = (v.3 - v.1) as f64;
        let espejo = m.is_some_and(|m| m.a * m.d - m.b * m.c < 0.0);
        let duda = if marcas { lista.duda(g) } else { Some(0) };
        for (k, s) in lista.subs(g).enumerate() {
            let vueltas = duda.unwrap_or_else(|| lista.vueltas.get(g.sub0 as usize + k).copied().unwrap_or(0)) as i32;
            esc.vueltas = if espejo { -vueltas } else { vueltas };
            match m {
                None => esc.poligono(s.iter().map(|p| Punto::new(p.x - ox, p.y - oy)), alto),
                Some(m) => esc.poligono(
                    s.iter().map(|&p| {
                        let q = m.aplicar(p);
                        Punto::new(q.x - ox, q.y - oy)
                    }),
                    alto,
                ),
            }
        }
    }

    fn pintar(&mut self, t: &mut Taller, lista: &Lista, g: &Geo, m: Option<&Matriz>, tinta: &Tinta) {
        let Some(v) = self.dentro(&self.caja_de(g, m)) else { return };
        let vent = self.ventana();
        let mut r = self.rect(lista, g, m).or_else(|| {
            self.rect_contiene_ventana(g, m, vent)
                .then(|| Caja::new(vent.0 as f64, vent.1 as f64, vent.2 as f64, vent.3 as f64))
        });
        // Si un rectángulo contiene entera la región viva del recorte vigente, su cobertura condicionada al
        // recorte es exactamente 1.0 (la cobertura real la aplica `restaurar` al mezclar con `fuera`).
        if let Some(rr) = &mut r
            && let Some(n) = self.niveles.last()
            && rr.x0 <= n.caja.x0 + 1e-6
            && rr.y0 <= n.caja.y0 + 1e-6
            && rr.x1 >= n.caja.x1 - 1e-6
            && rr.y1 >= n.caja.y1 - 1e-6
        {
            *rr = Caja::new(vent.0 as f64, vent.1 as f64, vent.2 as f64, vent.3 as f64);
        }
        if let Some(r) = &r
            && tinta.alfa >= 1.0
            && tinta.extra.is_none()
            && self.modo == Modo::Normal
            && r.contiene(&Caja::new(vent.0 as f64, vent.1 as f64, vent.2 as f64, vent.3 as f64))
        {
            return self.cubrir(tinta.rgb);
        }
        self.asentar();
        if let Some(r) = r {
            let (x0, x1) = (r.x0.max(v.0 as f64), r.x1.min(v.2 as f64));
            if x0 >= x1 {
                return;
            }
            let (i0, i1) = (x0 as usize, x1 as usize);
            let (f0, f1) = (x0.ceil() as usize, i1);
            if let Some(ex) = tinta.extra.as_deref()
                && let Some(p) = &ex.pintor
                && v.3 > v.1 + 1
                && self.modo == Modo::Normal
            {
                let (mut a0, mut a1) = (i0, (x1.ceil() as usize).min(v.2));
                let (mut vy0, mut vy1) = (v.1, v.3);
                if !self.niveles.is_empty() {
                    let (mut fa0, mut fa1) = (usize::MAX, 0usize);
                    let (mut fy0, mut fy1) = (usize::MAX, 0usize);
                    for y in v.1..v.3 {
                        let (e0, e1) = self.filas(y);
                        let (ra, rb) = (a0.max(e0), a1.min(e1));
                        if ra < rb {
                            fa0 = fa0.min(ra);
                            fa1 = fa1.max(rb);
                            fy0 = fy0.min(y);
                            fy1 = fy1.max(y + 1);
                        }
                    }
                    if fa0 >= fa1 || fy0 >= fy1 {
                        return;
                    }
                    (a0, a1, vy0, vy1) = (fa0, fa1, fy0, fy1);
                }
                if a0 < a1 {
                    let (bw, bh) = (a1 - a0, vy1 - vy0);
                    let esc = self.escala_fina;
                    let py0 = (self.y0 + vy0) / esc;
                    let py1 = (self.y0 + vy1 - 1) / esc;
                    let n_py = py1 - py0 + 1;
                    // En bandas sobremuestreadas (`escala_fina > 1`), evalúa primero 1 subfila por cada fila real
                    // de página; si la variación entre filas consecutivas es suave, reutiliza esa fila para todas
                    // sus subfilas. Si detecta cualquier borde nítido o salto de alfa, cae al bloque completo exacto.
                    let mut reducido = false;
                    if esc > 1 && n_py >= 2 && bh > n_py {
                        let need_red = bw * n_py;
                        if t.colores.len() < need_red {
                            t.colores.resize(need_red, [0.0; 4]);
                        }
                        let y_min = self.y0 + vy0;
                        let y_max = self.y0 + vy1 - 1;
                        for k in 0..n_py {
                            let y_sub = ((py0 + k) * esc + esc / 2).clamp(y_min, y_max);
                            p.fila(self.x0 + a0, y_sub, &mut t.colores[k * bw..(k + 1) * bw]);
                        }
                        reducido = (0..n_py - 1).all(|k| {
                            filas_suaves(&t.colores[k * bw..(k + 1) * bw], &t.colores[(k + 1) * bw..(k + 2) * bw])
                        });
                    }
                    if !reducido {
                        let need = bw * bh;
                        if t.colores.len() < need {
                            t.colores.resize(need, [0.0; 4]);
                        }
                        p.bloque(self.x0 + a0, self.y0 + vy0, bw, bh, &mut t.colores[..need]);
                    }
                    let dx = self.x0;
                    for y in vy0..vy1 {
                        let h = r.y1.min((y + 1) as f64) - r.y0.max(y as f64);
                        if h <= 0.0 {
                            continue;
                        }
                        let h = if h > 1.0 - 1e-9 { 1.0 } else { h };
                        let (e0, e1) = self.filas(y);
                        let (ra, rb) = (a0.max(e0), a1.min(e1));
                        if ra >= rb {
                            continue;
                        }
                        self.volcar_en(y, ra, rb);
                        let i0_px = y * self.ancho;
                        let dy = self.y0 + y;
                        let idx_fila = if reducido { (dy / esc) - py0 } else { y - vy0 };
                        let fila = &t.colores[idx_fila * bw..][..bw];
                        let opaco_directo = ex.mezcla == Mezcla::Normal
                            && ex.mascara.is_none()
                            && self.fondo.is_none()
                            && tinta.alfa >= 1.0
                            && h >= 1.0;
                        if opaco_directo && f0 <= i1 {
                            let mid_a = ra.max(f0);
                            let mid_b = rb.min(f1);
                            if ra < mid_a {
                                for x in ra..mid_a {
                                    let q = fila[x - a0];
                                    let al = (f0 as f64 - x0) as f32 * q[3];
                                    if al > 0.0 {
                                        normal(&mut self.px[i0_px + x], [q[0], q[1], q[2]], al);
                                    }
                                }
                            }
                            if mid_a < mid_b {
                                let dst = &mut self.px[i0_px + mid_a..i0_px + mid_b];
                                let src = &fila[mid_a - a0..mid_b - a0];
                                for (p, &q) in dst.iter_mut().zip(src) {
                                    if q[3] >= 1.0 {
                                        *p = [q[0], q[1], q[2], 1.0];
                                    } else if q[3] > 0.0 {
                                        normal(p, [q[0], q[1], q[2]], q[3]);
                                    }
                                }
                            }
                            if mid_b < rb {
                                for x in mid_b..rb {
                                    let q = fila[x - a0];
                                    let al = (x1 - f1 as f64).max(0.0) as f32 * q[3];
                                    if al > 0.0 {
                                        normal(&mut self.px[i0_px + x], [q[0], q[1], q[2]], al);
                                    }
                                }
                            }
                            continue;
                        }
                        for x in ra..rb {
                            let cx = if f0 > i1 {
                                x1 - x0
                            } else if x < f0 {
                                f0 as f64 - x0
                            } else if x >= f1 {
                                (x1 - f1 as f64).max(0.0)
                            } else {
                                1.0
                            };
                            let q = fila[x - a0];
                            let mut al = (h * cx) as f32 * tinta.alfa * q[3];
                            if al <= 0.0 {
                                continue;
                            }
                            if let Some(m) = &ex.mascara {
                                al *= m.en(dx + x, dy);
                            }
                            let f = self.fondo.as_ref().map(|f| f[i0_px + x]);
                            componer(&mut self.px[i0_px + x], [q[0], q[1], q[2]], al, ex.mezcla, f);
                        }
                    }
                }
                return;
            }
            for y in v.1..v.3 {
                let h = r.y1.min((y + 1) as f64) - r.y0.max(y as f64);
                if h <= 0.0 {
                    continue;
                }
                let h = if h > 1.0 - 1e-9 { 1.0 } else { h };
                if f0 > i1 {
                    // Todo dentro de un píxel.
                    self.tramo(t, y, i0, i0 + 1, (h * (x1 - x0)) as f32, tinta);
                    continue;
                }
                if f0 < f1 {
                    self.tramo(t, y, f0, f1, h as f32, tinta);
                }
                if f0 > i0 {
                    self.tramo(t, y, i0, i0 + 1, (h * (f0 as f64 - x0)) as f32, tinta);
                }
                let resto = x1 - f1 as f64;
                if resto > 1e-9 {
                    self.tramo(t, y, f1, f1 + 1, (h * resto) as f32, tinta);
                }
            }
            return;
        }
        if tinta.extra.is_none() {
            self.cargar(&mut t.esc, lista, g, m, v, g.forma == Forma::General);
            t.esc.rellenar(v.2 - v.0, v.3 - v.1, g.regla, g.forma != Forma::General, |f, x, c| match c {
                Trecho::Varios(c) => self.fila_lisa(v.1 + f, v.0 + x, c, tinta.rgb, tinta.alfa),
                Trecho::Liso(n, c) => self.tramo_liso(v.1 + f, v.0 + x, v.0 + x + n, c, tinta),
            });
            return;
        }
        let mut esc = std::mem::take(&mut t.esc);
        self.cargar(&mut esc, lista, g, m, v, g.forma == Forma::General);
        esc.rellenar(v.2 - v.0, v.3 - v.1, g.regla, g.forma != Forma::General, |f, x, c| {
            let (y, x) = (v.1 + f, v.0 + x);
            match c {
                Trecho::Varios(c) => self.fila(t, y, x, c, tinta),
                Trecho::Liso(n, c) => self.tramo(t, y, x, x + n, c, tinta),
            }
        });
        t.esc = esc;
    }

    fn acumular_motas(&self, t: &mut Taller, motas: &[Mota]) {
        let (x0, y0, x1, y1) = self.ventana();
        for m in motas {
            let (x, y) = ((m.x as usize).wrapping_sub(self.x0), (m.y as usize).wrapping_sub(self.y0));
            if x < x0 || y < y0 || x >= x1 || y >= y1 {
                continue;
            }
            let (e0, e1) = self.filas(y);
            if x < e0 || x >= e1 {
                continue;
            }
            let idx = y * self.ancho + x;
            let (mask, area) = &mut t.motas_acc[idx];
            let nm = mascara_sub(m.sub);
            if *area == 0.0 {
                t.motas_tocados.push(idx);
                *area = m.cubre;
                *mask = nm;
            } else if nm != 0 && *mask != 0 {
                let libres = nm & !*mask;
                if libres == nm {
                    *area = (*area + m.cubre).min(1.0);
                    *mask |= nm;
                } else if libres != 0 {
                    *area = (*area + m.cubre * (libres.count_ones() as f32 / nm.count_ones() as f32)).min(1.0);
                    *mask |= nm;
                }
            } else if nm == 0 && *mask != 0 {
                // Desborde minúsculo de borde (< 1/16 px): sumar sin ocupar bits de subpíxel.
                *area = (*area + m.cubre).min(1.0);
            } else {
                *area += (1.0 - *area) * m.cubre;
                *mask |= nm;
            }
        }
    }

    fn volcar_motas(&mut self, t: &mut Taller, rgb: [f32; 3], alfa: f32) {
        for idx in t.motas_tocados.drain(..) {
            let (_, a) = std::mem::take(&mut t.motas_acc[idx]);
            let (y, x) = (idx / self.ancho, idx % self.ancho);
            self.volcar_en(y, x, x + 1);
            normal(&mut self.px[idx], rgb, a * alfa);
        }
    }

    fn preparar_motas(&mut self, t: &mut Taller) {
        self.asentar();
        let n = self.ancho * self.alto;
        if t.motas_acc.len() < n {
            t.motas_acc.resize(n, (0, 0.0));
        }
        t.motas_tocados.clear();
    }

    fn motas(&mut self, motas: &[Mota], tinta: &Tinta) {
        let (x0, y0, x1, y1) = self.ventana();
        for m in motas {
            let (x, y) = ((m.x as usize).wrapping_sub(self.x0), (m.y as usize).wrapping_sub(self.y0));
            if x < x0 || y < y0 || x >= x1 || y >= y1 {
                continue;
            }
            let (e0, e1) = self.filas(y);
            if x >= e0 && x < e1 {
                self.volcar_en(y, x, x + 1);
                let i = y * self.ancho + x;
                if self.modo != Modo::Normal {
                    self.especial(i, tinta.rgb, m.cubre, tinta.alfa, Mezcla::Normal);
                    continue;
                }
                normal(&mut self.px[i], tinta.rgb, m.cubre * tinta.alfa);
            }
        }
    }

    fn discos(&mut self, pts: &[[f32; 2]], r: f32, tinta: &Tinta) {
        let (x0, y0, x1, y1) = self.ventana();
        let (ox, oy) = (self.x0 as f32, self.y0 as f32);
        let (wx0, wy0, wx1, wy1) = (x0 as f32 - r, y0 as f32 - r, x1 as f32 + r, y1 as f32 + r);
        let r2 = r * r;
        let area = std::f32::consts::PI * r2;
        // Área del disco más allá de una recta a distancia `d` del centro.
        let casquete = |d: f32| {
            if d >= r {
                0.0
            } else if d <= -r {
                area
            } else {
                r2 * (d / r).acos() - d * (r2 - d * d).sqrt()
            }
        };
        for &[cx, cy] in pts {
            let (cx, cy) = (cx - ox, cy - oy);
            if !(cx > wx0 && cx < wx1 && cy > wy0 && cy < wy1) {
                continue;
            }
            // El disco mide menos de un píxel: toca como mucho 2 × 2.
            let (bx, by) = ((cx - r).floor(), (cy - r).floor());
            let (dx, dy) = (bx + 1.0 - cx, by + 1.0 - cy);
            let (der, aba) = (casquete(dx), casquete(dy));
            let esq = if der <= 0.0 || aba <= 0.0 { 0.0 } else { cuadrante(dx, dy, r, area, &casquete) };
            let celdas = [(0, 0, area - der - aba + esq), (1, 0, der - esq), (0, 1, aba - esq), (1, 1, esq)];
            for (i, j, a) in celdas {
                if a <= 1e-9 {
                    continue;
                }
                let (x, y) = (bx as i64 + i, by as i64 + j);
                if x < x0 as i64 || y < y0 as i64 || x >= x1 as i64 || y >= y1 as i64 {
                    continue;
                }
                let (x, y) = (x as usize, y as usize);
                let (e0, e1) = self.filas(y);
                if x >= e0 && x < e1 {
                    self.volcar_en(y, x, x + 1);
                    let i = y * self.ancho + x;
                    if self.modo != Modo::Normal {
                        self.especial(i, tinta.rgb, a.min(1.0), tinta.alfa, Mezcla::Normal);
                        continue;
                    }
                    normal(&mut self.px[i], tinta.rgb, a.min(1.0) * tinta.alfa);
                }
            }
        }
    }

    /// Estampa glifos ya rasterizados (cobertura 0..=255) de `lista.estampas[ini..fin]`.
    fn glifos(&mut self, lista: &Lista, ini: usize, fin: usize, caja: &Caja, tinta: &Tinta, m: Option<&Matriz>) {
        const U8_A_F32: [f32; 256] = {
            let mut t = [0.0; 256];
            let mut i = 0;
            while i < 256 {
                t[i] = i as f32 / 255.0;
                i += 1;
            }
            t
        };
        let estampas = &lista.estampas[ini..fin];
        if estampas.is_empty() {
            return;
        }
        let rgb = tinta.rgb;
        let lleno = [rgb[0], rgb[1], rgb[2], 1.0];
        let rapido = self.modo == Modo::Normal && tinta.alfa >= 1.0;
        if let Some(m) = m {
            // Modo fino (`FINO × FINO`): cada píxel del glifo cubre un bloque `esc × esc`.
            let esc = m.a.round().max(1.0) as i32;
            let caja_esc = caja.por(m);
            let c_local = Caja::new(
                caja_esc.x0 - self.x0 as f64,
                caja_esc.y0 - self.y0 as f64,
                caja_esc.x1 - self.x0 as f64,
                caja_esc.y1 - self.y0 as f64,
            );
            let Some(v) = self.dentro(&c_local) else { return };
            let (vx0, vy0, vx1, vy1) = (v.0 as i32, v.1 as i32, v.2 as i32, v.3 as i32);
            let (ox_b, oy_b) = (self.x0 as i32, self.y0 as i32);
            for est in estampas {
                let masc = &lista.mascaras[est.mascara as usize];
                let (mw, mh) = (masc.ancho as i32, masc.alto as i32);
                let gx0 = (est.x + masc.ox as i32) * esc - ox_b;
                let gy0 = (est.y + masc.oy as i32) * esc - oy_b;
                let (x0, x1) = (gx0.max(vx0), (gx0 + mw * esc).min(vx1));
                let (y0, y1) = (gy0.max(vy0), (gy0 + mh * esc).min(vy1));
                if x0 >= x1 || y0 >= y1 {
                    continue;
                }
                let Some(cob) = &*masc.cob else { continue };
                for y in y0..y1 {
                    let yu = y as usize;
                    let (e0, e1) = self.filas(yu);
                    let (a, b) = ((x0 as usize).max(e0), (x1 as usize).min(e1));
                    if a >= b {
                        continue;
                    }
                    self.volcar_en(yu, a, b);
                    let my = ((y - gy0) / esc) as usize;
                    let fila_m = &cob[my * masc.ancho as usize..];
                    let base_px = yu * self.ancho;
                    for x in a..b {
                        let mx = ((x as i32 - gx0) / esc) as usize;
                        let c = fila_m[mx];
                        if c == 0 {
                            continue;
                        }
                        if rapido {
                            if c == 255 {
                                self.px[base_px + x] = lleno;
                            } else {
                                normal(&mut self.px[base_px + x], rgb, U8_A_F32[c as usize]);
                            }
                        } else if self.modo != Modo::Normal {
                            self.especial(base_px + x, rgb, U8_A_F32[c as usize], tinta.alfa, Mezcla::Normal);
                        } else {
                            normal(&mut self.px[base_px + x], rgb, U8_A_F32[c as usize] * tinta.alfa);
                        }
                    }
                }
            }
            return;
        }
        let c_local = Caja::new(
            caja.x0 - self.x0 as f64,
            caja.y0 - self.y0 as f64,
            caja.x1 - self.x0 as f64,
            caja.y1 - self.y0 as f64,
        );
        let Some(v) = self.dentro(&c_local) else { return };
        let (vx0, vy0, vx1, vy1) = (v.0 as i32, v.1 as i32, v.2 as i32, v.3 as i32);
        let (ox_b, oy_b) = (self.x0 as i32, self.y0 as i32);
        for est in estampas {
            let masc = &lista.mascaras[est.mascara as usize];
            let (mw, mh) = (masc.ancho as i32, masc.alto as i32);
            let gx0 = est.x + masc.ox as i32 - ox_b;
            let gy0 = est.y + masc.oy as i32 - oy_b;
            let (x0, x1) = (gx0.max(vx0), (gx0 + mw).min(vx1));
            let (y0, y1) = (gy0.max(vy0), (gy0 + mh).min(vy1));
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let Some(cob) = &*masc.cob else { continue };
            for y in y0..y1 {
                let yu = y as usize;
                let (e0, e1) = self.filas(yu);
                let (a, b) = ((x0 as usize).max(e0), (x1 as usize).min(e1));
                if a >= b {
                    continue;
                }
                self.volcar_en(yu, a, b);
                let src_off = ((y - gy0) * mw + (a as i32 - gx0)) as usize;
                let src = &cob[src_off..src_off + (b - a)];
                if rapido {
                    let dst = &mut self.px[yu * self.ancho + a..yu * self.ancho + b];
                    for (p, &c) in dst.iter_mut().zip(src) {
                        if c == 0 {
                            continue;
                        }
                        if c == 255 {
                            *p = lleno;
                        } else {
                            normal(p, rgb, U8_A_F32[c as usize]);
                        }
                    }
                } else {
                    let base_px = yu * self.ancho + a;
                    for (dx, &c) in src.iter().enumerate() {
                        if c == 0 {
                            continue;
                        }
                        let al = U8_A_F32[c as usize];
                        if self.modo != Modo::Normal {
                            self.especial(base_px + dx, rgb, al, tinta.alfa, Mezcla::Normal);
                        } else {
                            normal(&mut self.px[base_px + dx], rgb, al * tinta.alfa);
                        }
                    }
                }
            }
        }
    }

    fn recortar(&mut self, t: &mut Taller, lista: &Lista, g: Option<(&Geo, Regla)>, caja: &Caja, m: Option<&Matriz>) {
        if self.niveles.last().is_some_and(|n| n.vivas == 0) {
            return; // ya no queda nada visible en esta banda
        }
        let rect = match g {
            Some((g, _)) => self.rect(lista, g, m),
            None => Some(*caja),
        };
        let v = self.ventana();
        if let Some(r) = &rect
            && r.contiene(&Caja::new(v.0 as f64, v.1 as f64, v.2 as f64, v.3 as f64))
        {
            return; // no recorta nada
        }
        if rect.is_none()
            && let Some((g, _)) = g
            && self.rect_contiene_ventana(g, m, v)
        {
            return; // el rectángulo transformado contiene entera la ventana visible
        }
        const TOPE_NIVELES_RECORTE: usize = 512;
        const TOPE_PTS_CRUCES: usize = 65_536;
        let llenar_corte = |this: &Self,
                            esc: &mut Escaner,
                            corte: &mut Corte,
                            v: (usize, usize, usize, usize),
                            f_ini: usize,
                            filas: &[(usize, usize)]| {
            let alto = v.3 - v.1;
            match (rect, g) {
                (Some(r), _) => corte.rect((r.x0, r.x1), (r.y0, r.y1), v.1, alto),
                (None, Some((g, _))) if g.forma == Forma::Convexa && m.is_none() => {
                    if let Some(pts) = lista.subs(g).next() {
                        let o = Punto::new(this.x0 as f64, (this.y0 + v.1) as f64);
                        corte.convexa(pts, g.cimas, o, f_ini, filas, alto);
                    }
                }
                (None, Some((g, regla))) => {
                    let n_pts = lista.fines[g.sub1 as usize - 1] as usize - g.pt0 as usize;
                    if g.forma == Forma::General && n_pts > TOPE_PTS_CRUCES {
                        let o = Punto::new(this.x0 as f64, (this.y0 + v.1) as f64);
                        corte.path_denso(lista.subs(g), o, m, regla, (v.2, alto), n_pts);
                    } else {
                        // Las x quedan relativas a la banda.
                        this.cargar(esc, lista, g, m, (0, v.1, v.2, v.3), false);
                        corte.path(&esc.aristas, regla, g.forma != Forma::General, alto);
                    }
                }
                _ => {}
            }
        };
        if self.niveles.last().is_none_or(|n| n.prof != self.prof) {
            // Antes de reservar un nivel nuevo (320+ KB), comprobamos si este recorte realmente cambia
            // algo respecto al nivel vigente (p. ej. miles de recortes repetidos en `q ... W n`).
            if let Some(padre) = self.niveles.last() {
                let pv = (padre.x0, padre.y0, padre.x1, padre.y1);
                let alto = pv.3 - pv.1;
                let f_ini = padre.filas.iter().position(|f| f.0 < f.1).unwrap_or(alto);
                let f_fin = padre.filas.iter().rposition(|f| f.0 < f.1).map_or(f_ini, |f| f + 1);
                let fuera = f_ini >= f_fin
                    || caja.x1 <= pv.0 as f64
                    || caja.x0 >= pv.2 as f64
                    || caja.y1 <= (pv.1 + f_ini) as f64
                    || caja.y0 >= (pv.1 + f_fin) as f64;
                if !fuera {
                    llenar_corte(self, &mut t.esc, &mut t.corte, pv, f_ini, &padre.filas[f_ini..f_fin]);
                    if !padre.cambiaria(&t.corte, f_ini, f_fin) {
                        return;
                    }
                }
                if self.niveles.len() >= TOPE_NIVELES_RECORTE {
                    return;
                }
            }
            self.asentar();
            let w = self.dentro(caja).unwrap_or((v.0, v.1, v.0, v.1));
            let n = Nivel::new(self.niveles.last(), w, self.prof, &mut t.libres);
            self.niveles.push(n);
        }
        let Some(mut n) = self.niveles.pop() else { return };
        let v = (n.x0, n.y0, n.x1, n.y1);
        let alto = v.3 - v.1;
        // Lo que hay en un píxel de una fila.
        let loseta = self.loseta;
        let en = |lleno: Option<[f32; 3]>, pend: Option<Pend>, fila: &[Px], x: usize| match lleno {
            Some(c) => [c[0], c[1], c[2], 1.0],
            None => pend.and_then(|p| p.en(x, loseta)).unwrap_or(fila[x]),
        };
        if n.vivas > 0 {
            let f_ini = n.filas.iter().position(|f| f.0 < f.1).unwrap_or(alto);
            let f_fin = n.filas.iter().rposition(|f| f.0 < f.1).map_or(f_ini, |f| f + 1);
            let fuera = f_ini >= f_fin
                || caja.x1 <= v.0 as f64
                || caja.x0 >= v.2 as f64
                || caja.y1 <= (v.1 + f_ini) as f64
                || caja.y0 >= (v.1 + f_fin) as f64;
            if fuera {
                for f in f_ini..f_fin {
                    let y = v.1 + f;
                    let fila = &self.px[y * self.ancho..][..self.ancho];
                    n.vaciar_fila(f, |x| en(self.lleno, self.pend[y], fila, x));
                    if let Some(p) = &mut self.pend[y]
                        && n.prof == self.prof
                        && p.a as usize >= n.x0
                        && p.b as usize <= n.x1
                    {
                        self.pend[y] = None;
                    }
                }
                n.caja = Caja::VACIA;
                self.niveles.push(n);
                return;
            }
            n.caja = n.caja.cortar(rect.as_ref().unwrap_or(caja));
            llenar_corte(self, &mut t.esc, &mut t.corte, v, f_ini, &n.filas[f_ini..f_fin]);
            for f in f_ini..f_fin {
                if !t.corte.toca(f) {
                    continue;
                }
                let y = v.1 + f;
                let fila = &self.px[y * self.ancho..][..self.ancho];
                let (lleno, pend) = (self.lleno, self.pend[y]);
                let cambia = n.cortar_fila(f, &t.corte, &mut t.tmp, |x| en(lleno, pend, fila, x));
                if !cambia {
                    continue;
                }
                // El tramo pendiente solo hace falta donde aún se puede ver.
                if let Some(p) = &mut self.pend[y]
                    && n.prof == self.prof
                {
                    let (e0, e1) = n.filas[f];
                    if p.a as usize >= n.x0 && p.b as usize <= n.x1 {
                        p.a = p.a.max(e0 as u32);
                        p.b = p.b.min(e1 as u32);
                        if p.a >= p.b {
                            self.pend[y] = None;
                        }
                    }
                }
            }
        }
        self.niveles.push(n);
    }

    fn restaurar(&mut self, t: &mut Taller) {
        self.asentar();
        self.prof = self.prof.saturating_sub(1);
        while self.niveles.last().is_some_and(|n| n.prof > self.prof) {
            let Some(n) = self.niveles.pop() else { break };
            let w = n.x1 - n.x0;
            for y in n.y0..n.y1 {
                for &(a, b) in &n.cambios[y - n.y0] {
                    self.volcar_en(y, a as usize, b as usize);
                }
                let f = (y - n.y0) * w;
                let padre = self.niveles.last();
                let cambios = n.cambios[y - n.y0].iter().flat_map(|&(a, b)| a as usize..b as usize);
                for x in cambios.map(|x| x - n.x0) {
                    let c = n.c[f + x];
                    let cp = padre.map_or(1.0, |p| p.c[(y - p.y0) * (p.x1 - p.x0) + x + n.x0 - p.x0]);
                    if c != cp && cp > 1e-6 {
                        let q = &mut self.px[y * self.ancho + n.x0 + x];
                        let s = n.fuera[f + x];
                        for k in 0..4 {
                            q[k] = (s[k] + q[k] * c) / cp;
                        }
                    }
                }
            }
            n.soltar(self.niveles.is_empty(), &mut t.libres);
        }
    }

    fn grupo(&mut self, t: &mut Taller, g: &Grupo) {
        let caja = Caja::new(
            g.x0 as f64 - self.x0 as f64,
            g.y0 as f64 - self.y0 as f64,
            g.x1 as f64 - self.x0 as f64,
            g.y1 as f64 - self.y0 as f64,
        );
        let Some((x0, y0, x1, y1)) = self.dentro(&caja) else { return };
        // Los que se pintan más finos, por partes: así su memoria cabe en la caché.
        let paso = if g.fino > 1 { FILAS_FINAS } else { y1 - y0 };
        for y in (y0..y1).step_by(paso) {
            self.parte_de_grupo(t, g, (x0, y, x1, (y + paso).min(y1)));
        }
    }

    fn parte_de_grupo(&mut self, t: &mut Taller, g: &Grupo, (x0, y0, x1, y1): (usize, usize, usize, usize)) {
        let (w, h, n) = (x1 - x0, y1 - y0, g.fino);
        let (fw, fh) = (w * n, h * n);
        let (ox, oy) = ((self.x0 + x0) * n, (self.y0 + y0) * n);
        let base = (g.y0 * n) & !(FILAS - 1);
        let ind = g.indice.get_or_init(|| {
            (g.lista.ops.len() >= 16).then(|| Indice::new(&g.lista, base, g.y1 * n - base))
        });
        let mezcla_ops;
        let (pinta_ind, cuerdas_ind) = if let Some(ind) = ind {
            let b0 = (oy - base) / FILAS;
            let b1 = (oy + fh - 1 - base) / FILAS;
            let p = if b0 == b1 {
                ind.de(b0)
            } else {
                mezcla_ops = unir_bandas(ind, b0..=b1);
                &mezcla_ops
            };
            if p.is_empty() && g.capa.is_none() {
                return;
            }
            let c = (b0 == b1 && oy == base + b0 * FILAS && fh <= FILAS).then(|| ind.cuerdas_de(b0)).flatten();
            (Some((ind, p)), c)
        } else {
            (None, None)
        };
        for y in y0..y1 {
            self.volcar_en(y, x0, x1);
        }
        let n_px = fw * fh;
        let mut px = t.suelto_con(n_px);
        if let Some(c) = &g.capa {
            px[..n_px].fill([0.0; 4]);
            for y in 0..fh {
                let cy = oy + y;
                if cy >= c.y0 && cy < c.y0 + c.alto && ox >= c.x0 {
                    let i = (cy - c.y0) * c.ancho + ox - c.x0;
                    let n = fw.min(c.ancho - (ox - c.x0).min(c.ancho));
                    px[y * fw..][..n].copy_from_slice(&c.px[i..i + n]);
                }
            }
        }
        // Qué parte de cada píxel cubre el grupo, si importa.
        let mut forma = vec![];
        if self.modo == Modo::Golpe {
            if g.capa.is_some() {
                forma.extend(px[..n_px].iter().map(|p| [0.0, 0.0, 0.0, if p[3] > 0.0 { 1.0 } else { 0.0 }]));
            } else {
                forma.resize(n_px, [0.0; 4]);
            }
            let mut b = Banda::new(ox, oy, fw, fh, &mut forma);
            b.modo = Modo::Forma;
            b.escala_fina = self.escala_fina * n;
            match pinta_ind {
                Some((ind, p)) => b.ejecutar_con_indice(t, &g.lista, ind, p, cuerdas_ind, None, true),
                None => b.ejecutar(t, &g.lista, None, None),
            }
            b.terminar(t);
            reducir_slice(&mut forma, fw, n);
        }
        let mut b = if g.capa.is_some() {
            Banda::new(ox, oy, fw, fh, &mut px[..n_px])
        } else {
            Banda::vacia(ox, oy, fw, fh, &mut px[..n_px])
        };
        b.escala_fina = self.escala_fina * n;
        b.modo = match self.modo {
            Modo::Forma => Modo::Forma,
            _ if g.lista.golpe => Modo::Golpe,
            _ => Modo::Normal,
        };
        if !g.aislado && g.lista.funde {
            let mut f = t.suelto();
            f.reserve(n_px);
            for y in y0..y1 {
                let i = y * self.ancho;
                let uno = |x: usize| match &self.fondo {
                    // Dentro de un grupo knockout lo de debajo es lo que había al empezarlo.
                    d if self.modo == Modo::Golpe => d.as_ref().map_or([0.0; 4], |d| d[i + x]),
                    None => self.px[i + x],
                    Some(d) => {
                        let (p, q) = (self.px[i + x], d[i + x]);
                        std::array::from_fn(|k| p[k] + q[k] * (1.0 - p[3]))
                    }
                };
                let ini = f.len();
                for x in x0..x1 {
                    let p = uno(x);
                    f.extend(std::iter::repeat_n(p, n));
                }
                for _ in 1..n {
                    f.extend_from_within(ini..ini + fw);
                }
            }
            b.fondo = Some(f);
        }
        match pinta_ind {
            Some((ind, p)) => b.ejecutar_con_indice(t, &g.lista, ind, p, cuerdas_ind, None, true),
            None => b.ejecutar(t, &g.lista, None, None),
        }
        let todo_vacio = g.capa.is_none()
            && b.lleno.is_none()
            && b.niveles.is_empty()
            && b.pend.iter().all(|p| p.is_some_and(|p| p.hechas == 0 && p.c[3] == 0.0));
        if todo_vacio {
            if let Some(f) = b.fondo.take() {
                t.soltar(f);
            }
            drop(b);
            t.soltar(px);
            return;
        }
        b.terminar(t);
        if let Some(f) = b.fondo.take() {
            t.soltar(f);
        }
        drop(b);
        reducir_slice(&mut px[..n_px], fw, n);
        if g.mezcla == Mezcla::Normal && self.modo == Modo::Normal && self.fondo.is_none() {
            match (&g.mascara, g.alfa >= 1.0) {
                (None, true) => {
                    for y in 0..h {
                        let (e0, e1) = self.filas(y0 + y);
                        let (xa, xb) = (e0.max(x0), e1.min(x1));
                        if xa >= xb {
                            continue;
                        }
                        let src = &px[y * w + (xa - x0)..y * w + (xb - x0)];
                        let dst = &mut self.px[(y0 + y) * self.ancho + xa..(y0 + y) * self.ancho + xb];
                        for (p, &q) in dst.iter_mut().zip(src) {
                            let al = q[3];
                            if al <= 0.0 {
                                continue;
                            }
                            if al >= 1.0 {
                                *p = q;
                            } else {
                                let inv = 1.0 - al;
                                p[0] = q[0] + p[0] * inv;
                                p[1] = q[1] + p[1] * inv;
                                p[2] = q[2] + p[2] * inv;
                                p[3] = al + p[3] * inv;
                            }
                        }
                    }
                }
                (None, false) => {
                    let a = g.alfa;
                    for y in 0..h {
                        let (e0, e1) = self.filas(y0 + y);
                        let (xa, xb) = (e0.max(x0), e1.min(x1));
                        if xa >= xb {
                            continue;
                        }
                        let src = &px[y * w + (xa - x0)..y * w + (xb - x0)];
                        let dst = &mut self.px[(y0 + y) * self.ancho + xa..(y0 + y) * self.ancho + xb];
                        for (p, &q) in dst.iter_mut().zip(src) {
                            if q[3] <= 0.0 {
                                continue;
                            }
                            let al = q[3] * a;
                            let inv = 1.0 - al;
                            p[0] = q[0] * a + p[0] * inv;
                            p[1] = q[1] * a + p[1] * inv;
                            p[2] = q[2] * a + p[2] * inv;
                            p[3] = al + p[3] * inv;
                        }
                    }
                }
                (Some(m), _) => {
                    let ga = g.alfa;
                    for y in 0..h {
                        let (e0, e1) = self.filas(y0 + y);
                        let (xa, xb) = (e0.max(x0), e1.min(x1));
                        if xa >= xb {
                            continue;
                        }
                        let dy = self.y0 + y0 + y;
                        let i0_px = (y0 + y) * self.ancho;
                        let src_base = y * w;
                        for x in xa..xb {
                            let q = px[src_base + x - x0];
                            if q[3] <= 0.0 {
                                continue;
                            }
                            let a = ga * m.en(self.x0 + x, dy);
                            let al = q[3] * a;
                            let inv = 1.0 - al;
                            let p = &mut self.px[i0_px + x];
                            p[0] = q[0] * a + p[0] * inv;
                            p[1] = q[1] * a + p[1] * inv;
                            p[2] = q[2] * a + p[2] * inv;
                            p[3] = al + p[3] * inv;
                        }
                    }
                }
            }
        } else {
            for y in 0..h {
                let (e0, e1) = self.filas(y0 + y);
                for x in e0.max(x0)..e1.min(x1) {
                    let q = px[y * w + x - x0];
                    if q[3] <= 0.0 {
                        continue;
                    }
                    let mut a = g.alfa;
                    if let Some(m) = &g.mascara {
                        a *= m.en(self.x0 + x, self.y0 + y0 + y);
                    }
                    let i = (y0 + y) * self.ancho + x;
                    let rgb = desmultiplicar(q);
                    if self.modo != Modo::Normal {
                        let f = forma.get(y * w + x - x0).map_or(q[3], |f| f[3]).max(q[3]).min(1.0);
                        self.especial(i, rgb, f, (q[3] / f).min(1.0) * a, g.mezcla);
                        continue;
                    }
                    componer(
                        &mut self.px[i],
                        rgb,
                        q[3] * a,
                        g.mezcla,
                        self.fondo.as_ref().map(|f| f[i]),
                    );
                }
            }
        }
        t.soltar(px);
    }

    fn patron(&mut self, t: &mut Taller, lista: &Lista, p: &RellenoPatron, m: Option<&Matriz>) {
        const TOPE_PROF_MEDIA: u8 = 4;
        const TOPE_PROF_PATRON: u16 = 64;
        const TOPE_PATRONES_PROFUNDOS: u32 = 4096;
        if t.prof_patron == 0 {
            t.patrones_profundos = 0;
        }
        if t.prof_patron >= TOPE_PROF_PATRON {
            return;
        }
        if t.prof_patron >= 4 {
            if t.patrones_profundos >= TOPE_PATRONES_PROFUNDOS {
                return;
            }
            t.patrones_profundos += 1;
        }
        t.prof_patron += 1;
        self.patron_interno(t, lista, p, m, TOPE_PROF_MEDIA);
        t.prof_patron -= 1;
    }

    fn patron_interno(
        &mut self,
        t: &mut Taller,
        lista: &Lista,
        p: &RellenoPatron,
        m: Option<&Matriz>,
        tope_prof_media: u8,
    ) {
        let caja = self.caja_de(&p.geo, m);
        let Some(v) = self.dentro(&caja) else { return };
        let mc = m.map_or(p.m, |m| m.tras(&p.m));
        let (px, py) = p.celda.paso;
        let vx = mc.vector(Punto::new(px, 0.0));
        let vy = mc.vector(Punto::new(0.0, py));
        let (lx, ly) = (vx.x.hypot(vx.y), vy.x.hypot(vy.y));
        let lado = (mc.det() * px * py).abs().sqrt();
        let fina = self.fina || t.prof_media > 0;
        let min = if fina { CELDA_MIN } else { CELDA_MIN / SS as f64 };
        // Si un eje del mosaico es más estrecho que un subpíxel pero el otro se ve claramente,
        // promediamos solo en el eje estrecho y conservamos las bandas del eje largo.
        if t.prof_media < tope_prof_media
            && ((lx < min && ly >= min) || (ly < min && lx >= min))
            && let Some(inv) = mc.inversa()
            && let Some(tira) = tira_patron(t, &p.celda, inv, ly >= lx)
        {
            let ti = Tinta {
                rgb: [0.0; 3],
                alfa: p.alfa,
                extra: Some(Arc::new(Extra { pintor: Some(Arc::new(tira)), mezcla: Mezcla::Normal, mascara: None })),
            };
            self.pintar(t, lista, &p.geo, m, &ti);
            return;
        }
        // Celdas de la rejilla que tocan la ventana.
        let ventana = Caja::new(
            (self.x0 + v.0) as f64,
            (self.y0 + v.1) as f64,
            (self.x0 + v.2) as f64,
            (self.y0 + v.3) as f64,
        );
        let rango = rango(&p.celda, &mc, &ventana);
        let vale = |r: &((f64, f64), (f64, f64))| {
            let n = (r.0.1 - r.0.0 + 1.0).max(0.0) * (r.1.1 - r.1.0 + 1.0).max(0.0);
            n <= TOPE_CELDAS && r.0.0.abs() < 1e15 && r.1.0.abs() < 1e15
        };
        let r = match rango {
            Some(r) if lado >= min && t.prof_media < tope_prof_media && vale(&r) => r,
            _ => {
                let c = media(t, &p.celda);
                if c[3] > 0.0 {
                    let rgb = desmultiplicar(c);
                    let ti = Tinta::lisa(rgb, c[3].min(1.0) * p.alfa);
                    self.pintar(t, lista, &p.geo, m, &ti);
                }
                return;
            }
        };
        // Muchas y pequeñas (o muy solapadas consigo mismas): cada píxel sale de una tabla periódica.
        let cerca = |r: (f64, f64)| r.0.abs().max(r.1.abs()) < 1e6;
        let solape = (p.celda.caja.ancho() / px.abs()).max(1.0) * (p.celda.caja.alto() / py.abs()).max(1.0);
        if ((lado < CELDA_GRANDE && caja.ancho() * caja.alto() >= TABLA_MIN * lado * lado)
            || (solape > 64.0 && lado < 512.0))
            && cerca(r.0)
            && cerca(r.1)
            && let Some(ti) = tabulado(t, &p.celda, &mc, p.alfa)
        {
            self.pintar(t, lista, &p.geo, m, &ti);
            return;
        }
        if !fina && (lado < CELDA_GRANDE || p.alfa < 1.0 || self.modo != Modo::Normal) {
            // Solo sobremuestrear a SS×SS cuando la celda es pequeña; si solo hace falta agrupar `p.alfa < 1`
            // o `modo != Normal` en una celda grande, basta 1×1 (evita multiplicar 16× la memoria en patrones grandes).
            let ss = if lado < CELDA_GRANDE { SS } else { 1 };
            for y in v.1..v.3 {
                self.volcar_en(y, v.0, v.2);
            }
            let (w, h) = (v.2 - v.0, v.3 - v.1);
            let mut px = vec![[0.0; 4]; w * h * ss * ss];
            let k = ss as f64;
            let mut b = Banda::new(0, 0, w * ss, h * ss, &mut px);
            b.fina = true;
            let aqui = Matriz::new(k, 0.0, 0.0, k, -k * ventana.x0, -k * ventana.y0);
            let m2 = m.map_or(aqui, |m| aqui.tras(m));
            b.patron(t, lista, &RellenoPatron { geo: p.geo, celda: p.celda.clone(), m: p.m, alfa: 1.0 }, Some(&m2));
            b.terminar(t);
            let inv_ss2 = 1.0 / (ss * ss) as f32;
            for y in 0..h {
                let (e0, e1) = self.filas(v.1 + y);
                for x in e0.max(v.0)..e1.min(v.2) {
                    let mut s = [0.0f32; 4];
                    for j in 0..ss {
                        let i = (y * ss + j) * w * ss + (x - v.0) * ss;
                        for q in &px[i..i + ss] {
                            for c in 0..4 {
                                s[c] += q[c];
                            }
                        }
                    }
                    if s[3] > 0.0 {
                        let rgb = desmultiplicar(s);
                        let f = s[3] * inv_ss2;
                        if self.modo != Modo::Normal {
                            let i = (v.1 + y) * self.ancho + x;
                            self.especial(i, rgb, f, p.alfa, Mezcla::Normal);
                            continue;
                        }
                        let a = f * p.alfa;
                        normal(&mut self.px[(v.1 + y) * self.ancho + x], rgb, a);
                    }
                }
            }
            return;
        }
        self.prof += 1;
        self.recortar(t, lista, Some((&p.geo, p.geo.regla)), &caja, m);
        let (c, (i, j)) = (&p.celda, r);
        let separadas = c.caja.ancho() <= px.abs() * (1.0 + 1e-9) && c.caja.alto() <= py.abs() * (1.0 + 1e-9);
        if separadas && (i.0 < i.1 || j.0 < j.1) {
            self.celdas_sumadas(t, c, &mc, r, v);
        } else {
            self.celdas(t, c, &mc, r);
        }
        self.restaurar(t);
    }

    /// Celdas que no se montan unas en otras: se dibuja cada una aparte y se suman, porque en un píxel
    /// partido entre dos lo que tapa una es justo lo que deja la otra. Una encima de otra dejarían rendijas.
    fn celdas_sumadas(
        &mut self,
        t: &mut Taller,
        celda: &Celda,
        mc: &Matriz,
        ((i0, i1), (j0, j1)): Rango,
        v: (usize, usize, usize, usize),
    ) {
        let (w, h) = (v.2 - v.0, v.3 - v.1);
        let mut suma: Vec<Px> = vec![[0.0; 4]; w * h];
        let mut px: Vec<Px> = Vec::new();
        for j in j0 as i64..=j1 as i64 {
            for i in i0 as i64..=i1 as i64 {
                let mm = mc.tras(&Matriz::mover(i as f64 * celda.paso.0, j as f64 * celda.paso.1));
                let c = celda.caja.por(&mm);
                let c = Caja::new(
                    c.x0 - self.x0 as f64,
                    c.y0 - self.y0 as f64,
                    c.x1 - self.x0 as f64,
                    c.y1 - self.y0 as f64,
                );
                let Some(q) = self.dentro(&c) else { continue };
                let (a, b) = ((q.0.max(v.0), q.2.min(v.2)), (q.1.max(v.1), q.3.min(v.3)));
                if a.0 >= a.1 || b.0 >= b.1 {
                    continue;
                }
                let (cw, ch) = (a.1 - a.0, b.1 - b.0);
                px.clear();
                px.resize(cw * ch, [0.0; 4]);
                let mut una = Banda::new(self.x0 + a.0, self.y0 + b.0, cw, ch, &mut px);
                una.fina = self.fina;
                una.celdas(t, celda, mc, ((i as f64, i as f64), (j as f64, j as f64)));
                una.terminar(t);
                for (y, fila) in px.chunks_exact(cw).enumerate() {
                    let s = &mut suma[(b.0 - v.1 + y) * w + a.0 - v.0..][..cw];
                    for (s, p) in s.iter_mut().zip(fila) {
                        for k in 0..4 {
                            s[k] += p[k];
                        }
                    }
                }
            }
        }
        for y in v.1..v.3 {
            self.volcar_en(y, v.0, v.2);
            let (e0, e1) = self.filas(y);
            for x in e0.max(v.0)..e1.min(v.2) {
                let s = suma[(y - v.1) * w + x - v.0];
                if s[3] > 0.0 {
                    let rgb = desmultiplicar(s);
                    normal(&mut self.px[y * self.ancho + x], rgb, s[3].min(1.0));
                }
            }
        }
    }

    /// Dibuja una a una las celdas de un rango.
    fn celdas(&mut self, t: &mut Taller, celda: &Celda, mc: &Matriz, ((i0, i1), (j0, j1)): Rango) {
        let (px, py) = celda.paso;
        for j in j0 as i64..=j1 as i64 {
            for i in i0 as i64..=i1 as i64 {
                let mm = mc.tras(&Matriz::mover(i as f64 * px, j as f64 * py));
                let c = celda.caja.por(&mm);
                let c = Caja::new(
                    c.x0 - self.x0 as f64,
                    c.y0 - self.y0 as f64,
                    c.x1 - self.x0 as f64,
                    c.y1 - self.y0 as f64,
                );
                if self.dentro(&c).is_none() {
                    continue;
                }
                if celda.recortar {
                    let mut l = Lista::default();
                    let mut tr = crate::Trayecto::new();
                    tr.rectangulo(&celda.caja);
                    if let Some(g) = l.geo(&tr, Regla::NoNulo) {
                        self.prof += 1;
                        self.recortar(t, &l, Some((&g, Regla::NoNulo)), &c, Some(&mm));
                        self.ejecutar(t, &celda.lista, None, Some(&mm));
                        self.restaurar(t);
                    }
                } else {
                    self.ejecutar(t, &celda.lista, None, Some(&mm));
                }
            }
        }
    }

    /// Ejecuta en orden las operaciones que tocan la banda `k` del lienzo.
    fn ejecutar_banda(&mut self, t: &mut Taller, listas: Listas, k: usize, m: Option<&Matriz>) {
        let unica = listas.len() == 1;
        let mut li = 0;
        while li < listas.len() {
            if !unica && !listas[li].0.golpe && listas[li].1.estado.is_empty() && self.ancho != 0 {
                let ini = li;
                while li < listas.len() && !listas[li].0.golpe && listas[li].1.estado.is_empty() {
                    li += 1;
                }
                if li - ini >= 2 {
                    self.modo = Modo::Normal;
                    let mut pares = std::mem::take(&mut t.pares);
                    pares.clear();
                    for (j, item) in listas[ini..li].iter().enumerate() {
                        let lk = (ini + j) as u32;
                        pares.extend(item.1.de(k).iter().map(|&op| (lk, op)));
                    }
                    self.ejecutar_pares(t, listas, &pares, m);
                    t.pares = pares;
                    continue;
                }
                li = ini;
            }
            let (lista, indice) = &*listas[li];
            self.modo = if lista.golpe { Modo::Golpe } else { Modo::Normal };
            let cuerdas = if m.is_none() { indice.cuerdas_de(k) } else { None };
            self.ejecutar_con_indice(t, lista, indice, indice.de(k), cuerdas, m, unica);
            li += 1;
        }
    }

    fn ejecutar_pares(&mut self, t: &mut Taller, listas: Listas, mut pares: &[(u32, u32)], m: Option<&Matriz>) {
        while !pares.is_empty() {
            if self.modo == Modo::Normal
                && let Op::Motas(_, _, tinta0) = &listas[pares[0].0 as usize].0.ops[pares[0].1 as usize]
                && tinta0.alfa >= 1.0
            {
                let rgb = tinta0.rgb;
                let mut n = 1;
                while n < pares.len() {
                    let Op::Motas(_, _, ti) = &listas[pares[n].0 as usize].0.ops[pares[n].1 as usize] else { break };
                    if ti.rgb != rgb || ti.alfa < 1.0 {
                        break;
                    }
                    n += 1;
                }
                self.preparar_motas(t);
                for &(lk, ok) in &pares[..n] {
                    let lista = &listas[lk as usize].0;
                    if let Op::Motas(i, f, _) = &lista.ops[ok as usize] {
                        self.acumular_motas(t, &lista.motas[*i as usize..*f as usize]);
                    }
                }
                self.volcar_motas(t, rgb, 1.0);
                pares = &pares[n..];
                continue;
            }
            let (n, tipo) = if pares.len() >= 2 {
                crate::costuras::tiras_multi(listas, pares, self.ancho / self.escala_fina, &mut t.intervalos)
            } else {
                (1, TipoTiras::Ninguna)
            };
            match tipo {
                TipoTiras::Lisas => self.pintar_tiras_multi(t, listas, &pares[..n], m),
                TipoTiras::Pintadas => self.pintar_tiras_pintadas_multi(t, listas, &pares[..n], m),
                TipoTiras::Ninguna => {
                    for &(lk, ok) in &pares[..n] {
                        let lista = &listas[lk as usize].0;
                        self.ejecutar_una(t, lista, &lista.ops[ok as usize], m);
                    }
                }
            }
            pares = &pares[n..];
        }
    }

    /// Ejecuta en orden `pinta` intercalando las operaciones de estado de `indice`, saltándose ámbitos sin pintura
    /// y recortes rectangulares que no tocan nada de lo que se pinta dentro.
    #[allow(clippy::too_many_arguments)]
    fn ejecutar_con_indice(
        &mut self,
        t: &mut Taller,
        lista: &Lista,
        indice: &Indice,
        pinta: &[u32],
        cuerdas: Option<(&Cuerdas, &Cuerdas)>,
        m: Option<&Matriz>,
        unica: bool,
    ) {
        let mut j = 0;
        let mut s = 0;
        while s < indice.estado.len() {
            let e = indice.estado[s];
            let i = j;
            while j < pinta.len() && pinta[j] < e {
                j += 1;
            }
            if i < j {
                self.ejecutar(t, lista, Some(&pinta[i..j]), m);
            }
            let op = &lista.ops[e as usize];
            let fin = indice.salto[s] as usize;
            if matches!(op, Op::Guardar) && fin != 0 {
                let op_fin = indice.estado[fin];
                if j >= pinta.len() || pinta[j] > op_fin {
                    s = fin + 1;
                    continue;
                }
            }
            if let Some((a, b)) = cuerdas
                && self.cabe(a[s], b[s])
            {
                s += 1;
                continue;
            }
            if let Op::Recortar(g) = op
                && let Some(r) = self.rect(lista, g, m)
            {
                let v = self.ventana();
                if r.contiene(&Caja::new(v.0 as f64, v.1 as f64, v.2 as f64, v.3 as f64)) {
                    s += 1;
                    continue;
                }
                let op_fin = if fin != 0 {
                    Some(indice.estado[fin])
                } else if unica && self.prof == 0 {
                    Some(u32::MAX)
                } else {
                    None
                };
                if let Some(op_fin) = op_fin
                    && self.rect_cubre_pintas(lista, &r, &pinta[j..], op_fin, m)
                {
                    s += 1;
                    continue;
                }
            }
            self.ejecutar(t, lista, Some(std::slice::from_ref(&e)), m);
            s += 1;
        }
        if j < pinta.len() {
            self.ejecutar(t, lista, Some(&pinta[j..]), m);
        }
    }

    /// Si un recorte rectangular `r` contiene los píxeles de todas las pinturas de `pinta` anteriores a `op_fin`.
    fn rect_cubre_pintas(&self, lista: &Lista, r: &Caja, pinta: &[u32], op_fin: u32, m: Option<&Matriz>) -> bool {
        let (mut ux0, mut uy0, mut ux1, mut uy1) = (usize::MAX, usize::MAX, 0usize, 0usize);
        let mut vistas = 0usize;
        for &p in pinta {
            if p >= op_fin {
                break;
            }
            vistas += 1;
            if vistas > 64 {
                return false;
            }
            let c = match &lista.ops[p as usize] {
                Op::Pintar(pg, _) => self.caja_de(pg, m),
                Op::Patron(pp) => self.caja_de(&pp.geo, m),
                Op::Grupo(pg) if m.is_none() => Caja::new(
                    pg.x0 as f64 - self.x0 as f64,
                    pg.y0 as f64 - self.y0 as f64,
                    pg.x1 as f64 - self.x0 as f64,
                    pg.y1 as f64 - self.y0 as f64,
                ),
                _ => return false,
            };
            if let Some((a, b, d, e)) = self.dentro(&c) {
                ux0 = ux0.min(a);
                uy0 = uy0.min(b);
                ux1 = ux1.max(d);
                uy1 = uy1.max(e);
            }
        }
        ux0 >= ux1 || (r.x0 <= ux0 as f64 && r.x1 >= ux1 as f64 && r.y0 <= uy0 as f64 && r.y1 >= uy1 as f64)
    }

    /// Si un recorte convexo contiene todo lo que se ve de la banda, de [`FILAS`] filas. `a` y `b`: los extremos de
    /// su corte con la primera y la última línea. Entre las dos contiene al menos lo que hay entre las cuerdas.
    fn cabe(&self, a: [f32; 2], b: [f32; 2]) -> bool {
        // Lo que puede errar el redondeo, de sobra.
        const HOLGURA: f32 = 1.0 / 256.0;
        let (l0, r0) = (a[0] + HOLGURA, a[1] - HOLGURA);
        let (lp, rp) = ((b[0] - a[0]) / FILAS as f32, (b[1] - a[1]) / FILAS as f32);
        // Los que no llegan a las dos líneas llevan infinitos: ni siquiera se mira.
        if !(lp.is_finite() && rp.is_finite()) {
            return false;
        }
        let o = self.x0 as f32;
        let dentro = |y: usize, (e0, e1): (usize, usize)| {
            let (y, e0, e1) = (y as i32 as f32, e0 as i32 as f32 + o, e1 as i32 as f32 + o);
            let l = |y: f32| l0 + lp * y <= e0;
            let r = |y: f32| r0 + rp * y >= e1;
            (e0 >= e1) | (l(y) & l(y + 1.0) & r(y) & r(y + 1.0))
        };
        match self.niveles.last() {
            Some(n) => n.filas.iter().enumerate().fold(true, |s, (f, &e)| s & dentro(n.y0 + f, e)),
            None => (0..self.alto).all(|y| dentro(y, (0, self.ancho))),
        }
    }

    fn acumular_tira(&mut self, t: &mut Taller, lista: &Lista, op: &Op, m: Option<&Matriz>) -> [f32; 3] {
        let Op::Pintar(g, tinta) = op else { unreachable!() };
        if let Some(v) = self.dentro(&self.caja_de(g, m)) {
            self.cargar(&mut t.esc, lista, g, m, v, false);
            t.esc.rellenar(v.2 - v.0, v.3 - v.1, g.regla, true, |f, x, c| {
                let ini = (v.1 + f) * self.ancho + v.0 + x;
                let sal = &mut t.tinta_tiras[ini..];
                match c {
                    Trecho::Varios(c) => {
                        for (a, b) in sal.iter_mut().zip(c) {
                            *a += b * tinta.alfa;
                        }
                    }
                    Trecho::Liso(n, c) => {
                        for a in &mut sal[..n] {
                            *a += c * tinta.alfa;
                        }
                    }
                }
            });
        }
        tinta.rgb
    }

    fn volcar_tiras(&mut self, t: &mut Taller, rgb: [f32; 3]) {
        for (y, fila) in t.tinta_tiras.chunks_exact_mut(self.ancho).enumerate() {
            for a in fila.iter_mut() {
                *a = a.min(1.0);
            }
            self.fila_lisa(y, 0, fila, rgb, 1.0);
        }
    }

    /// En piezas disjuntas las áreas entintadas se suman. Componer cada pieza por
    /// separado dejaría pasar fondo donde dos bordes reparten un mismo píxel.
    fn pintar_tiras(&mut self, t: &mut Taller, lista: &Lista, ids: &[u32], m: Option<&Matriz>) {
        self.asentar();
        let n = self.ancho * self.alto;
        t.tinta_tiras.clear();
        t.tinta_tiras.resize(n, 0.0);
        let mut rgb = [0.0; 3];
        for &i in ids {
            rgb = self.acumular_tira(t, lista, &lista.ops[i as usize], m);
        }
        self.volcar_tiras(t, rgb);
    }

    fn pintar_tiras_multi(&mut self, t: &mut Taller, listas: Listas, pares: &[(u32, u32)], m: Option<&Matriz>) {
        self.asentar();
        let n = self.ancho * self.alto;
        t.tinta_tiras.clear();
        t.tinta_tiras.resize(n, 0.0);
        let mut rgb = [0.0; 3];
        for &(lk, ok) in pares {
            let lista = &listas[lk as usize].0;
            rgb = self.acumular_tira(t, lista, &lista.ops[ok as usize], m);
        }
        self.volcar_tiras(t, rgb);
    }

    fn acumular_tira_pintada(&mut self, t: &mut Taller, lista: &Lista, op: &Op, m: Option<&Matriz>) {
        let Op::Pintar(g, tinta) = op else { return };
        let Some(ex) = tinta.extra.as_deref() else { return };
        let Some(p) = &ex.pintor else { return };
        let Some(v) = self.dentro(&self.caja_de(g, m)) else { return };
        let Some(r) = self.rect(lista, g, m) else { return };
        let (x0, x1) = (r.x0.max(v.0 as f64), r.x1.min(v.2 as f64));
        if x0 >= x1 {
            return;
        }
        let (i0, i1) = (x0 as usize, x1 as usize);
        let (f0, f1) = (x0.ceil() as usize, i1);
        let (a0, a1) = (i0, (x1.ceil() as usize).min(v.2));
        if a0 >= a1 {
            return;
        }
        let bw = a1 - a0;
        if t.colores.len() < bw {
            t.colores.resize(bw, [0.0; 4]);
        }
        for y in v.1..v.3 {
            let h = r.y1.min((y + 1) as f64) - r.y0.max(y as f64);
            if h <= 0.0 {
                continue;
            }
            let h = if h > 1.0 - 1e-9 { 1.0 } else { h };
            let (e0, e1) = self.filas(y);
            let (ra, rb) = (a0.max(e0), a1.min(e1));
            if ra >= rb {
                continue;
            }
            p.fila(self.x0 + ra, self.y0 + y, &mut t.colores[..rb - ra]);
            let dst_fila = &mut t.rgba_tiras[y * self.ancho..][..self.ancho];
            for (k, x) in (ra..rb).enumerate() {
                let cx = if f0 > i1 {
                    x1 - x0
                } else if x < f0 {
                    f0 as f64 - x0
                } else if x >= f1 {
                    (x1 - f1 as f64).max(0.0)
                } else {
                    1.0
                };
                let q = t.colores[k];
                let a = (h * cx) as f32 * tinta.alfa * q[3];
                if a <= 0.0 {
                    continue;
                }
                let d = &mut dst_fila[x];
                d[0] += q[0] * a;
                d[1] += q[1] * a;
                d[2] += q[2] * a;
                d[3] += a;
            }
        }
    }

    fn volcar_tiras_pintadas(&mut self, t: &mut Taller) {
        for (y, fila) in t.rgba_tiras.chunks_exact(self.ancho).enumerate() {
            let (e0, e1) = self.filas(y);
            if e0 >= e1 {
                continue;
            }
            let mut volcado = false;
            let base = y * self.ancho;
            for x in e0..e1 {
                let mut s = fila[x];
                if s[3] <= 0.0 {
                    continue;
                }
                if !volcado {
                    self.volcar_en(y, e0, e1);
                    volcado = true;
                }
                if s[3] > 1.0 {
                    let inv = 1.0 / s[3];
                    s = [s[0] * inv, s[1] * inv, s[2] * inv, 1.0];
                }
                let dst = &mut self.px[base + x];
                if s[3] >= 1.0 - 1e-6 {
                    *dst = [s[0], s[1], s[2], 1.0];
                } else {
                    let inv = 1.0 - s[3];
                    for ch in 0..4 {
                        dst[ch] = s[ch] + dst[ch] * inv;
                    }
                }
            }
        }
    }

    fn pintar_tiras_pintadas(&mut self, t: &mut Taller, lista: &Lista, ids: &[u32], m: Option<&Matriz>) {
        self.asentar();
        let n = self.ancho * self.alto;
        t.rgba_tiras.clear();
        t.rgba_tiras.resize(n, [0.0; 4]);
        for &i in ids {
            self.acumular_tira_pintada(t, lista, &lista.ops[i as usize], m);
        }
        self.volcar_tiras_pintadas(t);
    }

    fn pintar_tiras_pintadas_multi(&mut self, t: &mut Taller, listas: Listas, pares: &[(u32, u32)], m: Option<&Matriz>) {
        self.asentar();
        let n = self.ancho * self.alto;
        t.rgba_tiras.clear();
        t.rgba_tiras.resize(n, [0.0; 4]);
        for &(lk, ok) in pares {
            let lista = &listas[lk as usize].0;
            self.acumular_tira_pintada(t, lista, &lista.ops[ok as usize], m);
        }
        self.volcar_tiras_pintadas(t);
    }

    #[inline]
    fn ejecutar_una(&mut self, t: &mut Taller, lista: &Lista, op: &Op, m: Option<&Matriz>) {
        if !matches!(op, Op::Guardar | Op::Recortar(_) | Op::Pintar(..)) {
            self.asentar();
        }
        match op {
            Op::Guardar => self.prof += 1,
            Op::Restaurar => self.restaurar(t),
            Op::Recortar(g) => {
                let c = self.caja_de(g, m);
                self.recortar(t, lista, Some((g, g.regla)), &c, m)
            }
            Op::Pintar(g, tinta) => self.pintar(t, lista, g, m, tinta),
            Op::Discos(i, f, r, tinta) => self.discos(&lista.discos[*i as usize..*f as usize], *r, tinta),
            Op::Motas(i, f, tinta) => self.motas(&lista.motas[*i as usize..*f as usize], tinta),
            Op::Glifos(i, f, caja, tinta) => self.glifos(lista, *i as usize, *f as usize, caja, tinta, m),
            Op::Grupo(g) => self.grupo(t, g),
            Op::Patron(p) => self.patron(t, lista, p, m),
        }
    }

    /// Ejecuta las operaciones `cuales` (o todas) con una transformación opcional.
    fn ejecutar(&mut self, t: &mut Taller, lista: &Lista, cuales: Option<&[u32]>, m: Option<&Matriz>) {
        match cuales {
            // Con índice, la única transformación posible es la escala del sobremuestreo.
            Some(mut v) if self.modo == Modo::Normal && self.ancho != 0 => {
                while !v.is_empty() {
                    if let Op::Motas(_, _, tinta0) = &lista.ops[v[0] as usize]
                        && tinta0.alfa >= 1.0
                    {
                        let rgb = tinta0.rgb;
                        let mut n = 1;
                        while n < v.len() {
                            let Op::Motas(_, _, ti) = &lista.ops[v[n] as usize] else { break };
                            if ti.rgb != rgb || ti.alfa < 1.0 {
                                break;
                            }
                            n += 1;
                        }
                        self.preparar_motas(t);
                        for &id in &v[..n] {
                            if let Op::Motas(i, f, _) = &lista.ops[id as usize] {
                                self.acumular_motas(t, &lista.motas[*i as usize..*f as usize]);
                            }
                        }
                        self.volcar_motas(t, rgb, 1.0);
                        v = &v[n..];
                        continue;
                    }
                    let (n, tipo) = if v.len() >= 2 {
                        crate::costuras::tiras(lista, v, self.ancho / self.escala_fina, &mut t.intervalos)
                    } else {
                        (1, TipoTiras::Ninguna)
                    };
                    match tipo {
                        TipoTiras::Lisas => self.pintar_tiras(t, lista, &v[..n], m),
                        TipoTiras::Pintadas => self.pintar_tiras_pintadas(t, lista, &v[..n], m),
                        TipoTiras::Ninguna => {
                            for &i in &v[..n] {
                                self.ejecutar_una(t, lista, &lista.ops[i as usize], m);
                            }
                        }
                    }
                    v = &v[n..];
                }
            }
            Some(v) => v.iter().for_each(|&i| self.ejecutar_una(t, lista, &lista.ops[i as usize], m)),
            None => lista.ops.iter().for_each(|o| self.ejecutar_una(t, lista, o, m)),
        }
    }

    fn terminar(&mut self, t: &mut Taller) {
        self.cerrar(t);
        for y in 0..self.alto {
            self.volcar(y);
        }
    }

    /// Lo mismo, y pasa la banda a bytes: lo que sigue pendiente, sin escribirlo antes.
    fn terminar_en<const N: usize>(&mut self, t: &mut Taller, sal: &mut [u8]) {
        if self.niveles.is_empty()
            && let Some(c) = self.lleno.take()
        {
            return lisos::<N>(a_byte([c[0], c[1], c[2], 1.0]), sal);
        }
        self.cerrar(t);
        let (ancho, lado) = (self.ancho, 1 << self.loseta);
        for (y, sal) in sal.chunks_exact_mut(ancho * N).enumerate() {
            let Some(p) = &self.pend[y] else {
                a_bytes::<N>(&self.px[y * ancho..][..ancho], sal);
                continue;
            };
            let (a, b) = (p.a as usize, p.b as usize);
            if p.hechas == 0 && a == 0 && b == ancho {
                lisos::<N>(a_byte(p.c), sal);
                continue;
            }
            let fila = &self.px[y * ancho..][..ancho];
            let mut x = 0;
            while x < ancho {
                let ini = x;
                if p.en(x, self.loseta).is_some() {
                    while x < b && p.en(x, self.loseta).is_some() {
                        x = ((x | (lado - 1)) + 1).min(b);
                    }
                    lisos::<N>(a_byte(p.c), &mut sal[ini * N..x * N]);
                } else {
                    while x < ancho && p.en(x, self.loseta).is_none() {
                        let fin = (x | (lado - 1)) + 1;
                        x = if x < a { fin.min(a) } else { fin }.min(ancho);
                    }
                    a_bytes::<N>(&fila[ini..x], &mut sal[ini * N..x * N]);
                }
            }
        }
    }

    /// Deja todo resuelto salvo lo pendiente.
    fn cerrar(&mut self, t: &mut Taller) {
        self.asentar();
        while !self.niveles.is_empty() {
            self.prof = self.niveles.last().map_or(1, |n| n.prof.max(1));
            if self.niveles.last().is_some_and(|n| n.prof == 0) {
                // Recorte sin `Guardar`: se resuelve como si lo hubiera.
                if let Some(n) = self.niveles.last_mut() {
                    n.prof = 1;
                }
            }
            self.restaurar(t);
        }
    }
}

/// Escribe en una fila las losetas `cuales` de un tramo.
fn escribir(fila: &mut [Px], p: &Pend, mut cuales: u64, loseta: u32) {
    while cuales != 0 {
        // Las seguidas, de una vez.
        let i = cuales.trailing_zeros();
        let n = (cuales >> i).trailing_ones();
        cuales &= !(!0 >> (64 - n) << i);
        let (a, b) = ((p.a as usize).max((i as usize) << loseta), (p.b as usize).min(((i + n) as usize) << loseta));
        if a < b {
            fila[a..b].fill(p.c);
        }
    }
}

/// Comprueba si dos filas consecutivas de página de un `Pintor` varían de forma suave (sin bordes nítidos
/// ni saltos de alfa), condición bajo la cual reutilizar una muestra por fila de página preserva la media.
#[inline]
fn filas_suaves(a: &[Px], b: &[Px]) -> bool {
    const MAX_ALFA: f32 = 0.06;
    const MAX_COLOR: f32 = 0.15;
    for (p, q) in a.iter().zip(b) {
        let da = (p[3] - q[3]).abs();
        if da > MAX_ALFA || (p[3] == 0.0) != (q[3] == 0.0) {
            return false;
        }
        if p[3] > 0.0
            && ((p[0] - q[0]).abs() > MAX_COLOR
                || (p[1] - q[1]).abs() > MAX_COLOR
                || (p[2] - q[2]).abs() > MAX_COLOR)
        {
            return false;
        }
    }
    true
}

/// Deja al principio de `px`, de `ancho` píxeles de fila, la media de cada bloque `n` × `n`.
fn reducir_slice(px: &mut [Px], ancho: usize, n: usize) {
    match n {
        0 | 1 => {}
        2 => reducir_const::<2>(px, ancho),
        4 => reducir_const::<4>(px, ancho),
        _ => {
            let w = ancho / n;
            let k = 1.0 / (n * n) as f32;
            let filas = px.len() / (ancho * n);
            for y in 0..filas {
                for x in 0..w {
                    let mut s = [0.0f32; 4];
                    for j in 0..n {
                        for p in &px[(y * n + j) * ancho + x * n..][..n] {
                            s[0] += p[0];
                            s[1] += p[1];
                            s[2] += p[2];
                            s[3] += p[3];
                        }
                    }
                    px[y * w + x] = [s[0] * k, s[1] * k, s[2] * k, s[3] * k];
                }
            }
        }
    }
}

#[inline]
fn reducir_const<const N: usize>(px: &mut [Px], ancho: usize) {
    let w = ancho / N;
    let k = 1.0 / (N * N) as f32;
    let filas = px.len() / (ancho * N);
    for y in 0..filas {
        for x in 0..w {
            let mut s = [0.0f32; 4];
            for j in 0..N {
                let base = (y * N + j) * ancho + x * N;
                for p in &px[base..base + N] {
                    s[0] += p[0];
                    s[1] += p[1];
                    s[2] += p[2];
                    s[3] += p[3];
                }
            }
            // Va por delante de lo que queda por leer.
            px[y * w + x] = [s[0] * k, s[1] * k, s[2] * k, s[3] * k];
        }
    }
}

/// Primera y última celda en cada eje.
type Rango = ((f64, f64), (f64, f64));

/// Celdas cuya caja toca una ventana en píxeles.
fn rango(c: &Celda, mc: &Matriz, ventana: &Caja) -> Option<Rango> {
    let v = ventana.por(&mc.inversa()?);
    let b = &c.caja;
    let eje = |a0: f64, a1: f64, b0: f64, b1: f64, s: f64| {
        let (u, w) = ((a0 - b1) / s, (a1 - b0) / s);
        (u.min(w).ceil(), u.max(w).floor())
    };
    Some((eje(v.x0, v.x1, b.x0, b.x1, c.paso.0), eje(v.y0, v.y1, b.y0, b.y1, c.paso.1)))
}

/// Un mosaico como tinta, con su celda tabulada para esa matriz. `None` si no se puede tabular.
fn tabulado(t: &mut Taller, c: &Celda, mc: &Matriz, alfa: f32) -> Option<Tinta> {
    let rejilla = Rejilla::new(c.paso, (c.caja.x0, c.caja.y0), mc)?;
    let clave = [mc.a, mc.b, mc.c, mc.d].map(f64::to_bits);
    let hueco = {
        let mut v = c.tablas.0.lock().ok()?;
        match v.iter().find(|h| h.0 == clave) {
            Some(h) => h.1.clone(),
            None => {
                if v.len() >= TOPE_TABLAS {
                    v.remove(0);
                }
                let h = EnTabla::default();
                v.push((clave, h.clone()));
                h
            }
        }
    };
    let tabla = hueco.get_or_init(|| {
        let (w, h) = (rejilla.ancho, rejilla.alto);
        let r = rango(c, &rejilla.m, &Caja::new(0.0, 0.0, w as f64, h as f64))?;
        let cabe = (r.0.1 - r.0.0 + 1.0) * (r.1.1 - r.1.0 + 1.0) <= 64.0;
        if cabe {
            let mut px = vec![[0.0; 4]; w * h];
            let mut b = Banda::new(0, 0, w, h, &mut px);
            b.fina = true;
            b.celdas(t, c, &rejilla.m, r);
            b.terminar(t);
            return Tabla::new(&rejilla, &px, mc).map(Arc::new);
        }
        // Celda mucho mayor que el paso: se dibuja una sola vez a resolución acotada y se pliega sobre el periodo `w × h`.
        let (px_s, py_s) = (c.paso.0.abs(), c.paso.1.abs());
        if px_s <= 0.0 || py_s <= 0.0 {
            return None;
        }
        let rx = (c.caja.ancho() / px_s).max(1.0);
        let ry = (c.caja.alto() / py_s).max(1.0);
        let esc_x = (2048.0 / (w as f64 * rx)).min(1.0);
        let esc_y = (2048.0 / (h as f64 * ry)).min(1.0);
        let sw = ((w as f64 * esc_x).floor() as usize).max(8);
        let sh = ((h as f64 * esc_y).floor() as usize).max(8);
        let tw = ((sw as f64 * rx).ceil() as usize).clamp(sw, 2048);
        let th = ((sh as f64 * ry).ceil() as usize).clamp(sh, 2048);
        let (sx, sy) = (sw as f64 / px_s, sh as f64 / py_s);
        let m_cel = Matriz::new(sx, 0.0, 0.0, sy, -c.caja.x0 * sx, -c.caja.y0 * sy);
        let mut cel_px = vec![[0.0; 4]; tw * th];
        let mut b = Banda::new(0, 0, tw, th, &mut cel_px);
        b.fina = true;
        b.ejecutar(t, &c.lista, None, Some(&m_cel));
        b.terminar(t);
        let mut per = vec![[0.0; 4]; sw * sh];
        let nbx = tw.div_ceil(sw);
        let nby = th.div_ceil(sh);
        for ly in (0..nby).rev() {
            for kx in (0..nbx).rev() {
                for dy in 0..sh {
                    let ty = ly * sh + dy;
                    if ty >= th {
                        continue;
                    }
                    let src_f = &cel_px[ty * tw..][..tw];
                    let dst_f = &mut per[dy * sw..][..sw];
                    let tx0 = kx * sw;
                    let lim = sw.min(tw.saturating_sub(tx0));
                    for dx in 0..lim {
                        let s = src_f[tx0 + dx];
                        if s[3] <= 0.0 {
                            continue;
                        }
                        let inv_a = 1.0 - s[3];
                        let d = &mut dst_f[dx];
                        for ch in 0..4 {
                            d[ch] = s[ch] + d[ch] * inv_a;
                        }
                    }
                }
            }
        }
        // Reescalamos el periodo `sw × sh` a `w × h` para coincidir con `rejilla`.
        let mut px = vec![[0.0; 4]; w * h];
        for y in 0..h {
            let sy_i = (y * sh / h).min(sh - 1);
            for x in 0..w {
                let sx_i = (x * sw / w).min(sw - 1);
                px[y * w + x] = per[sy_i * sw + sx_i];
            }
        }
        Tabla::new(&rejilla, &px, mc).map(Arc::new)
    });
    let pintor = Tabulado { tabla: tabla.clone()?, m: rejilla.m.tras(&mc.inversa()?) };
    let extra = Extra { pintor: Some(Arc::new(pintor)), ..Extra::default() };
    Some(Tinta { rgb: [0.0; 3], alfa, extra: Some(Arc::new(extra)) })
}

/// Área del disco de radio `r` con x > `a` e y > `b`.
fn cuadrante(a: f32, b: f32, r: f32, area: f32, casquete: &impl Fn(f32) -> f32) -> f32 {
    let r2 = r * r;
    if a * a + b * b >= r2 {
        return match (a > 0.0, b > 0.0) {
            (true, true) => 0.0,
            (true, false) => casquete(a),
            (false, true) => casquete(b),
            (false, false) => area - casquete(-a) - casquete(-b),
        };
    }
    let x = (r2 - b * b).max(0.0).sqrt();
    let f = |x: f32| 0.5 * (x * (r2 - x * x).max(0.0).sqrt() + r2 * (x / r).clamp(-1.0, 1.0).asin());
    // Con la esquina en la mitad de abajo, más allá de `x` la cuerda entera queda por encima de `b`.
    let resto = if b < 0.0 { casquete(x) } else { 0.0 };
    f(x) - f(a) - b * (x - a) + resto
}

/// Reconstruye la máscara de 8×8 subpíxeles de una [`Mota`] rectangular.
#[inline]
fn mascara_sub(sub: u16) -> u64 {
    if sub & 0x8000 == 0 {
        return 0;
    }
    let x0 = (sub & 7) as u32;
    let dx = ((sub >> 3) & 7) as u32 + 1;
    let y0 = ((sub >> 6) & 7) as u32;
    let dy = ((sub >> 9) & 7) as u32 + 1;
    let fila: u64 = (((1u64 << dx) - 1) << x0) & 0xFF;
    let mut m = 0u64;
    for r in y0..(y0 + dy).min(8) {
        m |= fila << (r * 8);
    }
    m
}

/// Perfil 1D de un mosaico muy estrecho en un eje pero visible en el otro.
struct TiraPatron {
    perfil: Vec<Px>,
    /// Fila de `mc.inversa()` que proyecta `(x, y)` de píxeles a la coordenada del eje largo en la celda.
    ax: f64,
    ay: f64,
    ao: f64,
    origen: f64,
    largo: f64,
    paso: f64,
}

impl Pintor for TiraPatron {
    fn fila(&self, x0: usize, y: usize, sal: &mut [Px]) {
        let n = self.perfil.len() as f64;
        if n == 0.0 || self.paso <= 0.0 || self.largo <= 0.0 {
            sal.fill([0.0; 4]);
            return;
        }
        let inv_largo = n / self.largo;
        let muestras: [f64; 16] = std::array::from_fn(|k| {
            self.ax * ((k % 4) as f64 * 0.25 + 0.125) + self.ay * ((k / 4) as f64 * 0.25 + 0.125)
        });
        let base_y = self.ay * y as f64 + self.ao - self.origen;
        for (i, s) in sal.iter_mut().enumerate() {
            let base = self.ax * (x0 + i) as f64 + base_y;
            let mut acc = [0.0f32; 4];
            for &d in &muestras {
                let u = (base + d).rem_euclid(self.paso);
                if u < self.largo {
                    let idx = ((u * inv_largo) as usize).min(self.perfil.len() - 1);
                    let q = self.perfil[idx];
                    for ch in 0..4 {
                        acc[ch] += q[ch];
                    }
                }
            }
            *s = if acc[3] > 0.0 {
                let rgb = desmultiplicar(acc);
                [rgb[0], rgb[1], rgb[2], (acc[3] / 16.0).min(1.0)]
            } else {
                [0.0; 4]
            };
        }
    }
}

fn tira_patron(t: &mut Taller, c: &Arc<Celda>, inv: Matriz, eje_y: bool) -> Option<TiraPatron> {
    let b = c.caja;
    if !(b.ancho() > 0.0 && b.alto() > 0.0 && b.ancho().is_finite() && b.alto().is_finite()) {
        return None;
    }
    let n = LADO_MEDIA;
    let mut px = vec![[0.0; 4]; n * n];
    let (ex, ey) = (n as f64 / b.ancho(), n as f64 / b.alto());
    let m = Matriz::new(ex, 0.0, 0.0, ey, -b.x0 * ex, -b.y0 * ey);
    t.prof_media = t.prof_media.saturating_add(1);
    let mut banda = Banda::new(0, 0, n, n, &mut px);
    banda.ejecutar(t, &c.lista, None, Some(&m));
    banda.terminar(t);
    t.prof_media -= 1;

    let (paso_corto, largo_corto, paso_largo, largo_largo, origen) = if eje_y {
        (c.paso.0.abs(), b.ancho(), c.paso.1.abs(), b.alto(), b.y0)
    } else {
        (c.paso.1.abs(), b.alto(), c.paso.0.abs(), b.ancho(), b.x0)
    };
    if paso_corto <= 0.0 || paso_largo <= 0.0 {
        return None;
    }
    let factor = (largo_corto / paso_corto) / n as f64;
    let mut perfil = vec![[0.0f32; 4]; n];
    for j in 0..n {
        let mut s = [0.0f64; 4];
        for i in 0..n {
            let p = if eje_y { px[j * n + i] } else { px[i * n + j] };
            for ch in 0..4 {
                s[ch] += p[ch] as f64;
            }
        }
        s = s.map(|v| v * factor);
        if s[3] > 1.0 {
            let k = 1.0 / s[3];
            s = s.map(|v| v * k);
        }
        perfil[j] = s.map(|v| v as f32);
    }
    // Si la celda solapa en el eje largo, plegamos el perfil 1D a un periodo `paso_largo`.
    let (perfil, largo_final) = if largo_largo > paso_largo * (1.0 + 1e-6) {
        let sp = ((n as f64 * paso_largo / largo_largo).round() as usize).max(1);
        let mut per = vec![[0.0f32; 4]; sp];
        let bloques = n.div_ceil(sp);
        for k in (0..bloques).rev() {
            for (d, dst) in per.iter_mut().enumerate() {
                let idx = k * sp + d;
                if idx >= n {
                    continue;
                }
                let s = perfil[idx];
                if s[3] <= 0.0 {
                    continue;
                }
                let inv_a = 1.0 - s[3];
                for ch in 0..4 {
                    dst[ch] = s[ch] + dst[ch] * inv_a;
                }
            }
        }
        (per, paso_largo)
    } else {
        (perfil, largo_largo)
    };
    let (ax, ay, ao) = if eje_y { (inv.b, inv.d, inv.f) } else { (inv.a, inv.c, inv.e) };
    Some(TiraPatron { perfil, ax, ay, ao, origen, largo: largo_final, paso: paso_largo })
}

/// Color medio (premultiplicado) de un patrón: la integral de su celda, con las celdas anidadas por su
/// media, entre el área del paso.
pub fn media(t: &mut Taller, c: &Arc<Celda>) -> Px {
    if let Some(m) = c.media.get() {
        return *m;
    }
    t.prof_media = t.prof_media.saturating_add(1);
    let n = LADO_MEDIA;
    let b = c.caja;
    let mut s = [0.0f64; 4];
    if b.ancho() > 0.0 && b.alto() > 0.0 && b.ancho().is_finite() && b.alto().is_finite() {
        let mut px = vec![[0.0; 4]; n * n];
        let (ex, ey) = (n as f64 / b.ancho(), n as f64 / b.alto());
        let m = Matriz::new(ex, 0.0, 0.0, ey, -b.x0 * ex, -b.y0 * ey);
        let mut banda = Banda::new(0, 0, n, n, &mut px);
        banda.ejecutar(t, &c.lista, None, Some(&m));
        banda.terminar(t);
        for p in &px {
            for k in 0..4 {
                s[k] += p[k] as f64;
            }
        }
        let f = (b.ancho() * b.alto()) / (c.paso.0 * c.paso.1).abs() / (n * n) as f64;
        s = s.map(|v| v * f);
        if s[3] > 1.0 {
            let k = 1.0 / s[3];
            s = s.map(|v| v * k);
        }
    }
    t.prof_media -= 1;
    *c.media.get_or_init(|| s.map(|v| v as f32))
}

/// Filas que toca una operación, o `None` si es de estado.
fn filas_de(lista: &Lista, op: &Op) -> Option<(f64, f64)> {
    match op {
        Op::Guardar | Op::Restaurar | Op::Recortar(_) => None,
        Op::Pintar(g, _) => Some((g.caja.y0, g.caja.y1)),
        Op::Glifos(_, _, caja, _) => Some((caja.y0, caja.y1)),
        Op::Patron(p) => Some((p.geo.caja.y0, p.geo.caja.y1)),
        Op::Grupo(g) => Some((g.y0 as f64, g.y1 as f64)),
        Op::Motas(i, f, _) => {
            let v = &lista.motas[*i as usize..*f as usize];
            let (a, b) = v.iter().fold((u32::MAX, 0), |(a, b), m| (a.min(m.y), b.max(m.y)));
            Some((a as f64, b as f64 + 0.5))
        }
        Op::Discos(i, f, r, _) => {
            let d = &lista.discos[*i as usize..*f as usize];
            let (mut a, mut b) = (f32::INFINITY, f32::NEG_INFINITY);
            for p in d {
                a = a.min(p[1]);
                b = b.max(p[1]);
            }
            Some(((a - r) as f64, (b + r) as f64))
        }
    }
}

/// Las [`Indice::cuerdas`] de una lista en un lienzo de `n` bandas desde la fila `y0`; ninguna si no compensa.
fn cuerdas(lista: &Lista, estado: &[u32], y0: usize, n: usize) -> Vec<[f32; 2]> {
    let convexo = |i: u32| match &lista.ops[i as usize] {
        Op::Recortar(g) if g.forma == Forma::Convexa => Some(g),
        _ => None,
    };
    let cuantos = estado.iter().filter(|&&i| convexo(i).is_some()).count();
    if cuantos < 32 || cuantos < estado.len() / 2 {
        return Vec::new();
    }
    let ancho = estado.len();
    let mut v = vec![[f32::INFINITY, f32::NEG_INFINITY]; ancho * (n + 1)];
    let linea = |k: usize| (y0 + k * FILAS) as f64;
    for (s, g) in estado.iter().enumerate().filter_map(|(s, &i)| Some((s, convexo(i)?))) {
        let Some(pts) = lista.subs(g).next() else { continue };
        let Some(mut p) = pts.last().copied() else { continue };
        for &q in pts {
            let (a, b) = if p.y < q.y { (p, q) } else { (q, p) };
            p = q;
            // Las líneas de `a.y` a `b.y`; en un lado horizontal no hace falta ninguna: están en los de al lado.
            let de = |y: f64| ((y - y0 as f64) / FILAS as f64).clamp(-1.0, n as f64 + 1.0);
            let (i, j) = (de(a.y).ceil().max(0.0) as usize, de(b.y).floor());
            if a.y == b.y || j < i as f64 {
                continue;
            }
            let m = (b.x - a.x) / (b.y - a.y);
            for k in i..=(j as usize).min(n) {
                let x = (a.x + m * (linea(k) - a.y)) as f32;
                let c = &mut v[k * ancho + s];
                *c = [c[0].min(x), c[1].max(x)];
            }
        }
    }
    v
}

/// Las x entre las que una línea corta cada recorte.
type Cuerdas = [[f32; 2]];

/// Qué operaciones de una lista tocan cada banda de un lienzo.
#[derive(Default)]
pub struct Indice {
    /// Las de estado (`Guardar`, `Restaurar`, `Recortar`), que van en todas.
    estado: Vec<u32>,
    /// Para cada `Guardar`, el índice en `estado` de su `Restaurar`; para cada `Recortar`, el del `Restaurar`
    /// que cierra su ámbito. `0` si no tiene cierre en esta lista.
    salto: Vec<u32>,
    /// Dónde empieza en `ops` cada banda.
    ini: Vec<u32>,
    ops: Vec<u32>,
    /// Si hay muchos recortes convexos, por cada línea entre bandas y cada operación de estado, las x entre las que
    /// el recorte la corta. Infinitos si no es un recorte convexo o no llega. Así, una banda sabe cuáles no le
    /// quitan nada sin ir a buscar sus puntos.
    cuerdas: Vec<[f32; 2]>,
}

/// Junta, ordenadas y sin repetir, las operaciones de varias bandas contiguas de un índice.
fn unir_bandas(ind: &Indice, bandas: std::ops::RangeInclusive<usize>) -> Vec<u32> {
    let mut v = Vec::new();
    for k in bandas {
        v.extend_from_slice(ind.de(k));
    }
    v.sort_unstable();
    v.dedup();
    v
}

impl Indice {
    /// `y0` y `alto`: las filas del lienzo.
    pub fn new(lista: &Lista, y0: usize, alto: usize) -> Indice {
        let n = alto.div_ceil(FILAS);
        let mut estado = Vec::new();
        let mut ini = vec![0u32; n + 2];
        let mut rangos: Vec<(u32, u32)> = Vec::with_capacity(lista.ops.len());
        for (i, op) in lista.ops.iter().enumerate() {
            let Some((a, b)) = filas_de(lista, op) else {
                estado.push(i as u32);
                rangos.push((0, 0));
                continue;
            };
            let y = |v: f64| ((v - y0 as f64) / FILAS as f64).clamp(-1.0, n as f64 + 1.0);
            let a = (y(a).floor().max(0.0) as usize).min(n);
            let b = ((y(b).floor() + 1.0).max(0.0) as usize).min(n);
            for c in &mut ini[a + 2..(b + 2).max(a + 2)] {
                *c += 1;
            }
            rangos.push((a as u32, b as u32));
        }
        for k in 2..n + 2 {
            ini[k] += ini[k - 1];
        }
        let mut ops = vec![0; ini[n + 1] as usize];
        for (i, &(a, b)) in rangos.iter().enumerate() {
            for k in a as usize..b as usize {
                ops[ini[k + 1] as usize] = i as u32;
                ini[k + 1] += 1;
            }
        }
        ini.truncate(n + 1);
        let mut salto = vec![0u32; estado.len()];
        let mut pila = Vec::new();
        for (s, &i) in estado.iter().enumerate() {
            match &lista.ops[i as usize] {
                Op::Guardar => pila.push(s),
                Op::Restaurar => {
                    if let Some(a) = pila.pop() {
                        salto[a] = s as u32;
                    }
                }
                _ => {}
            }
        }
        pila.clear();
        for (s, &i) in estado.iter().enumerate() {
            match &lista.ops[i as usize] {
                Op::Guardar => pila.push(salto[s] as usize),
                Op::Restaurar => {
                    pila.pop();
                }
                Op::Recortar(_) => salto[s] = pila.last().copied().unwrap_or(0) as u32,
                _ => {}
            }
        }
        let cuerdas = cuerdas(lista, &estado, y0, n);
        Indice { estado, salto, ini, ops, cuerdas }
    }

    /// Las cuerdas en la primera y la última línea de una banda, si las hay.
    fn cuerdas_de(&self, banda: usize) -> Option<(&Cuerdas, &Cuerdas)> {
        let n = self.estado.len();
        let v = self.cuerdas.get(banda * n..(banda + 2) * n).filter(|v| !v.is_empty())?;
        Some(v.split_at(n))
    }

    /// Las que pintan en una banda.
    fn de(&self, banda: usize) -> &[u32] {
        match (self.ini.get(banda), self.ini.get(banda + 1)) {
            (Some(&a), Some(&b)) => &self.ops[a as usize..b as usize],
            _ => &[],
        }
    }

    /// Los índices de las operaciones de estado.
    pub fn estado(&self) -> &[u32] {
        &self.estado
    }

    pub fn peso(&self) -> usize {
        (self.estado.len() + self.salto.len() + self.ops.len() + self.ini.len() + 2 * self.cuerdas.len()) * 4
    }
}

/// Listas que se pintan una detrás de otra, con sus índices: los recortes de una siguen vigentes en la siguiente.
pub type Listas<'a> = &'a [Arc<(Lista, Indice)>];

/// Memoria que se reaprovecha: la de trabajo de cada hilo, de una banda a otra, y lo que se conserve de una página
/// para la siguiente. Estrenarla cuesta más que pintar una página sencilla.
#[derive(Default)]
pub struct Talleres {
    libres: Mutex<Vec<Taller>>,
    listas: Mutex<Vec<Lista>>,
    /// Los bytes de una página que ya no se usa.
    lienzo: Mutex<Vec<u8>>,
}

impl Talleres {
    fn con(&self, f: impl FnOnce(&mut Taller)) {
        let mut t = self.libres.lock().ok().and_then(|mut v| v.pop()).unwrap_or_default();
        f(&mut t);
        if let Ok(mut v) = self.libres.lock() {
            v.push(t);
        }
    }

    /// Entre páginas: conserva la memoria de unos cuantos hilos, y solo la que gasta una página corriente.
    pub fn aligerar(&self) {
        const TOPE: usize = 2 << 20;
        if let Ok(mut v) = self.libres.lock() {
            v.retain(|t| t.peso() <= TOPE);
            v.truncate(32);
        }
    }

    /// Listas vacías de otras páginas.
    pub fn listas(&self) -> Vec<Lista> {
        self.listas.lock().map(|mut v| std::mem::take(&mut *v)).unwrap_or_default()
    }

    /// Guarda la memoria de unas listas que ya se han pintado, si no es mucha.
    pub fn guardar(&self, listas: impl Iterator<Item = Lista>) {
        const TOPE: usize = 1 << 20;
        let Ok(mut v) = self.listas.lock() else { return };
        for mut l in listas.filter(|l| l.reservado() <= TOPE).take(64) {
            l.vaciar();
            v.push(Lista { fija: false, funde: false, golpe: false, ..l });
        }
        v.truncate(64);
    }

    /// Guarda los bytes de una página para la próxima.
    pub fn reciclar(&self, v: Vec<u8>) {
        if let Ok(mut l) = self.lienzo.lock() {
            *l = v;
        }
    }

    /// `largo` bytes cualesquiera, reciclados si los hay y no sobran muchos.
    fn lienzo(&self, largo: usize) -> Option<Vec<u8>> {
        let mut v = self.lienzo.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default();
        if v.capacity() >= largo && v.capacity() / 4 <= largo {
            v.resize(largo, 0);
            return Some(v);
        }
        drop(v);
        // Pedirla a ceros no toca la memoria: la estrena cada hilo con su banda. Antes se mira si la hay.
        Vec::<u8>::new().try_reserve_exact(largo).ok()?;
        Some(vec![0u8; largo])
    }
}

impl Taller {
    /// Bytes que ocupa lo que más puede crecer.
    fn peso(&self) -> usize {
        let px = self.px.capacity() + self.colores.capacity() + self.sueltos.iter().map(|v| v.capacity()).sum::<usize>();
        self.esc.peso() + self.corte.peso() + self.libres.peso() + px * size_of::<Px>()
    }

    /// Píxeles para un grupo: ninguno, pero con la memoria de otro si la hay.
    fn suelto(&mut self) -> Vec<Px> {
        let mut v = self.sueltos.pop().unwrap_or_default();
        v.clear();
        v
    }

    /// Píxeles para un grupo con al menos `n` elementos ya reservados (su contenido es arbitrario).
    fn suelto_con(&mut self, n: usize) -> Vec<Px> {
        let mut v = self.sueltos.pop().unwrap_or_default();
        if v.len() < n {
            v.resize(n, [0.0; 4]);
        }
        v
    }

    fn soltar(&mut self, v: Vec<Px>) {
        const TOPE: usize = 8;
        if self.sueltos.len() < TOPE {
            self.sueltos.push(v);
        }
    }
}

const GLIFOS_POR_LOTE: usize = 8;

/// Contornos y máscaras que se pueden resolver antes de que las bandas se esperen entre sí.
struct Dudas<'a> {
    listas: Listas<'a>,
    /// Lista y dudoso donde empieza cada lote, y al final donde acaba todo.
    cortes: Vec<(usize, usize)>,
    glifos: Vec<&'a crate::GlifoRaster>,
    lotes: usize,
}

impl<'a> Dudas<'a> {
    fn new(listas: Listas<'a>) -> Self {
        const PUNTOS: usize = 2000;
        let mut cortes = vec![(0, 0)];
        let mut glifos = Vec::new();
        let mut n = 0;
        for (l, (lista, _)) in listas.iter().map(|l| &**l).enumerate() {
            glifos.extend(lista.mascaras.iter().filter(|m| LazyLock::get(&m.cob).is_none()).map(Arc::as_ref));
            for k in 0..lista.dudosos() {
                if n >= PUNTOS {
                    cortes.push((l, k));
                    n = 0;
                }
                n += lista.puntos_dudosos(k);
            }
        }
        let lotes = if n > 0 { cortes.len() } else { cortes.len() - 1 };
        cortes.push((listas.len(), 0));
        let lotes = lotes + glifos.len().div_ceil(GLIFOS_POR_LOTE);
        Dudas { listas, cortes, glifos, lotes }
    }

    fn mirar(&self, i: usize) {
        let n = self.glifos.len().div_ceil(GLIFOS_POR_LOTE);
        if i < n {
            for g in self.glifos[i * GLIFOS_POR_LOTE..].iter().take(GLIFOS_POR_LOTE) {
                LazyLock::force(&g.cob);
            }
            return;
        }
        let i = i - n;
        let (a, b) = (self.cortes[i], self.cortes[i + 1]);
        for (l, (lista, _)) in self.listas.iter().map(|l| &**l).enumerate().take(b.0 + 1).skip(a.0) {
            let fin = if l == b.0 { b.1 } else { lista.dudosos() };
            for k in (if l == a.0 { a.1 } else { 0 })..fin {
                lista.resolver(k);
            }
        }
    }
}

/// Píxeles premultiplicados a bytes sobre blanco, con el alfa a 255 si lo hay.
fn a_bytes<const N: usize>(px: &[Px], sal: &mut [u8]) {
    let (pg, pr) = px.as_chunks::<8>();
    let (sg, sr) = sal.split_at_mut(pg.len() * 8 * N);
    for (p, s) in pg.iter().zip(sg.chunks_exact_mut(8 * N)) {
        a_bytes_8::<N>(p, s);
    }
    if !pr.is_empty() {
        let (mut p, mut s) = ([[0.0; 4]; 8], [0u8; 32]);
        p[..pr.len()].copy_from_slice(pr);
        a_bytes_8::<N>(&p, &mut s[..8 * N]);
        let n = sr.len();
        sr.copy_from_slice(&s[..n]);
    }
}

/// Un píxel sobre blanco, en 24 bits.
#[inline(always)]
fn a_byte(p: Px) -> u32 {
    // Sumar 2^23 deja el entero más cercano en los bits bajos.
    const DOS23: f32 = 8388608.0;
    let f = 1.0 - p[3];
    // Un `map` por paso y comparaciones sueltas (`clamp` cuida los NaN): así sale con instrucciones de cuatro.
    let v = p.map(|c| c + f);
    let v = v.map(|c| if c > 0.0 { c } else { 0.0 });
    let v = v.map(|c| if c < 1.0 { c } else { 1.0 });
    let v = v.map(|c| c * 255.0 + DOS23);
    u32::from_le_bytes(v.map(|c| c.to_bits() as u8)) & 0xff_ffff
}

/// Muchos píxeles del mismo color, dado por [`a_byte`].
#[inline]
fn lisos<const N: usize>(c: u32, s: &mut [u8]) {
    let bytes = (c | 255 << 24).to_le_bytes();
    if N == 4 {
        return s.as_chunks_mut::<4>().0.iter_mut().for_each(|s| *s = bytes);
    }
    if bytes[0] == bytes[1] && bytes[1] == bytes[2] {
        return s.fill(bytes[0]);
    }
    let doce: [u8; 12] = std::array::from_fn(|i| bytes[i % 3]);
    let (g, r) = s.as_chunks_mut::<12>();
    g.iter_mut().for_each(|s| *s = doce);
    r.iter_mut().zip(doce).for_each(|(s, c)| *s = c);
}

#[inline]
fn a_bytes_8<const N: usize>(p: &[Px; 8], s: &mut [u8]) {
    if p.iter().all(|p| *p == [0.0; 4]) {
        return s.fill(255);
    }
    // Dentro de una figura son todos iguales: basta con uno.
    let uno = p[0].map(f32::to_bits);
    if p.iter().fold(0, |a, p| (0..4).fold(a, |a, i| a | p[i].to_bits() ^ uno[i])) == 0 {
        return lisos::<N>(a_byte(p[0]), s);
    }
    let t = p.map(a_byte);
    if N == 3 {
        // Cuatro píxeles son tres palabras.
        for (s, t) in s.as_chunks_mut::<12>().0.iter_mut().zip(t.as_chunks::<4>().0) {
            let w = [t[0] | t[1] << 24, t[1] >> 8 | t[2] << 16, t[2] >> 16 | t[3] << 8];
            for (s, w) in s.as_chunks_mut::<4>().0.iter_mut().zip(w) {
                *s = w.to_le_bytes();
            }
        }
    } else {
        for (s, t) in s.as_chunks_mut::<4>().0.iter_mut().zip(t) {
            *s = (t | 255 << 24).to_le_bytes();
        }
    }
}

/// Pinta las listas sobre la capa, por bandas.
pub fn pintar_listas(capa: &mut Capa, listas: Listas, talleres: &Talleres, reparto: Reparto) {
    if capa.ancho == 0 || capa.alto == 0 || listas.iter().all(|l| l.0.ops.is_empty()) {
        return;
    }
    let (ancho, x0, y0) = (capa.ancho, capa.x0, capa.y0);
    let trozos: Vec<Mutex<&mut [Px]>> = capa.px.chunks_mut(FILAS * ancho).map(Mutex::new).collect();
    let dudas = Dudas::new(listas);
    reparto(dudas.lotes + trozos.len(), &|i| {
        let Some(i) = i.checked_sub(dudas.lotes) else { return dudas.mirar(i) };
        if listas.iter().all(|l| l.1.de(i).is_empty()) {
            return;
        }
        let Ok(mut px) = trozos[i].lock() else { return };
        let alto = px.len() / ancho;
        talleres.con(|t| {
            let mut b = Banda::new(x0, y0 + i * FILAS, ancho, alto, &mut px);
            b.ejecutar_banda(t, listas, i, None);
            b.terminar(t);
        });
    });
}

type Cerrada = Arc<(Lista, Indice)>;

/// Una banda a medio pintar: sus píxeles, lo que tiene sin asentar y cuántas listas lleva.
#[derive(Default)]
struct Viva {
    px: Vec<Px>,
    pend: Vec<Option<Pend>>,
    lleno: Option<[f32; 3]>,
    niveles: Vec<Nivel>,
    prof: u32,
    listas: usize,
}

impl Viva {
    /// Sigue pintando donde se dejó. `y`: su primera fila.
    fn con(&mut self, (x0, y, ancho): (usize, usize, usize), f: impl FnOnce(&mut Banda)) {
        let alto = self.px.len() / ancho.max(1);
        let mut b = Banda::new(x0, y, ancho, alto, &mut self.px);
        if !self.pend.is_empty() {
            b.pend = std::mem::take(&mut self.pend);
        }
        (b.lleno, b.niveles, b.prof) = (self.lleno, std::mem::take(&mut self.niveles), self.prof);
        f(&mut b);
        (self.pend, self.lleno, self.niveles, self.prof) = (b.pend, b.lleno, b.niveles, b.prof);
    }
}

/// Lo que llega a una [`Obra`]. Todo por orden de llegada.
#[derive(Default)]
struct Cola {
    /// Las listas, mientras le falten a alguna banda.
    listas: Vec<Option<Cerrada>>,
    /// Cuántas bandas no la han pintado.
    faltan: Vec<usize>,
    /// Lo que pesan todas hasta cada una.
    hasta: Vec<usize>,
    /// Las operaciones de las que llegaron antes de abrir.
    pinturas: usize,
}

/// Un lienzo donde se pintan listas que van llegando, sin esperar a que estén todas: cada banda va por donde va. Así
/// el trabajo de pintar rellena los huecos de quien las hace, y su memoria se vuelve a usar mientras aún está en la
/// caché. Los recortes de una lista siguen puestos en las siguientes.
pub struct Obra {
    /// x0, y0, ancho, alto.
    marco: (usize, usize, usize, usize),
    bandas: Vec<Mutex<Viva>>,
    /// Lo que pesan las listas que lleva pintadas cada banda, y las que han llegado.
    pintado: Vec<AtomicUsize>,
    llegado: AtomicUsize,
    /// Lo que pesan las que aún le faltan a alguna.
    vivo: AtomicUsize,
    cola: Mutex<Cola>,
    /// Si ya se puede pintar.
    abierta: AtomicBool,
    /// Si se ha pintado algo.
    tocada: AtomicBool,
    talleres: Arc<Talleres>,
}

impl Obra {
    /// `espera`: no pintar hasta estar seguros de que [`pintar_en_bytes`] no vería costuras en estas listas. `None` si
    /// no hay memoria.
    pub fn new(marco: (usize, usize, usize, usize), talleres: Arc<Talleres>, espera: bool) -> Option<Obra> {
        let (_, _, ancho, alto) = marco;
        let largo = ancho.checked_mul(alto)?;
        Vec::<Px>::new().try_reserve_exact(largo).ok()?;
        let n = if ancho > 0 { alto.div_ceil(FILAS) } else { 0 };
        // A cero sin tocarlos: los estrena quien los pinta.
        let px = |i: usize| vec![[0.0; 4]; FILAS.min(alto - i * FILAS) * ancho];
        Some(Obra {
            marco,
            bandas: (0..n).map(|i| Mutex::new(Viva { px: px(i), ..Viva::default() })).collect(),
            pintado: (0..n).map(|_| AtomicUsize::new(0)).collect(),
            llegado: AtomicUsize::new(0),
            vivo: AtomicUsize::new(0),
            cola: Mutex::default(),
            abierta: AtomicBool::new(!espera),
            tocada: AtomicBool::new(false),
            talleres,
        })
    }

    /// Añade una lista encima de las que ya hay. Quien la llame desde varios hilos pone el orden.
    pub fn poner(&self, l: Cerrada) {
        let peso = l.0.peso() + l.1.peso();
        let Ok(mut c) = self.cola.lock() else { return };
        if !self.abierta.load(Ordering::Relaxed) && descarta(&mut c.pinturas, &l.0) {
            self.abierta.store(true, Ordering::Relaxed);
        }
        let total = c.hasta.last().copied().unwrap_or(0) + peso;
        c.listas.push(Some(l));
        c.faltan.push(self.bandas.len());
        c.hasta.push(total);
        self.vivo.fetch_add(peso, Ordering::Relaxed);
        self.llegado.store(total, Ordering::Release);
    }

    /// Lo que pesan las listas que aún hay que guardar.
    pub fn vivo(&self) -> usize {
        self.vivo.load(Ordering::Relaxed)
    }

    /// Pinta las bandas a las que les falta más de `peso`, menos las que ya tenga otro hilo, y pasa a `libre` las
    /// listas que no hacen falta más. `por`: por qué banda se empieza a mirar.
    pub fn avanzar(&self, por: usize, peso: usize, libre: &dyn Fn(Lista)) {
        if !self.abierta.load(Ordering::Relaxed) {
            return;
        }
        let n = self.bandas.len();
        for i in (0..n).map(|k| (por + k) % n) {
            if self.llegado.load(Ordering::Acquire) > self.pintado[i].load(Ordering::Relaxed) + peso
                && let Ok(mut v) = self.bandas[i].try_lock()
            {
                self.pintar(i, &mut v, libre);
            }
        }
    }

    /// Dónde empieza una banda.
    fn sitio(&self, i: usize) -> (usize, usize, usize) {
        (self.marco.0, self.marco.1 + i * FILAS, self.marco.2)
    }

    /// Pinta en una banda todo lo que haya llegado.
    fn pintar(&self, i: usize, v: &mut Viva, libre: &dyn Fn(Lista)) {
        let ini = v.listas;
        let (listas, total) = {
            let Ok(c) = self.cola.lock() else { return };
            // Ninguna de estas se ha soltado: a esta banda le faltan.
            (c.listas[ini..].iter().flatten().cloned().collect::<Vec<_>>(), c.hasta.last().copied().unwrap_or(0))
        };
        if listas.iter().any(|l| !l.1.de(i).is_empty() || !l.1.estado.is_empty()) {
            self.tocada.store(true, Ordering::Relaxed);
            self.talleres.con(|t| v.con(self.sitio(i), |b| b.ejecutar_banda(t, &listas, i, None)));
        }
        v.listas = ini + listas.len();
        self.pintado[i].store(total, Ordering::Relaxed);
        let mut sueltas = listas;
        if let Ok(mut c) = self.cola.lock() {
            let c = &mut *c;
            for k in ini..v.listas {
                c.faltan[k] -= 1;
                if c.faltan[k] == 0 {
                    let peso = c.hasta[k] - k.checked_sub(1).map_or(0, |k| c.hasta[k]);
                    self.vivo.fetch_sub(peso, Ordering::Relaxed);
                    sueltas.extend(c.listas[k].take());
                }
            }
        }
        // La última copia que se suelte es la que se aprovecha.
        for mut l in sueltas.into_iter().filter_map(Arc::into_inner).map(|l| l.0) {
            l.vaciar();
            libre(l);
        }
    }

    /// Si no se ha pintado nada aún, da las listas y la obra ya no sirve; si no, `None`.
    pub fn intacta(&mut self) -> Option<Vec<Cerrada>> {
        if *self.tocada.get_mut() {
            return None;
        }
        Some(std::mem::take(&mut self.cola.get_mut().ok()?.listas).into_iter().flatten().collect())
    }

    /// Pinta todo lo que falta. Los recortes se quedan puestos.
    pub fn apurar(&mut self, reparto: Reparto, libre: &(dyn Fn(Lista) + Sync)) {
        self.todas(reparto, libre, &|_, _, _| ());
        // Ya no hace falta saber cómo han ido llegando.
        self.cola = Mutex::default();
        self.abierta = AtomicBool::new(true);
        self.llegado = AtomicUsize::new(0);
        for (p, b) in self.pintado.iter_mut().zip(&mut self.bandas) {
            *p.get_mut() = 0;
            if let Ok(b) = b.get_mut() {
                b.listas = 0;
            }
        }
    }

    /// Lo mismo, y a cada banda, cuando está al día, le hace algo.
    fn todas(&self, reparto: Reparto, libre: &(dyn Fn(Lista) + Sync), luego: &(dyn Fn(usize, &mut Banda, &mut Taller) + Sync)) {
        let listas: Vec<Cerrada> = self.cola.lock().map(|c| c.listas.iter().flatten().cloned().collect()).unwrap_or_default();
        let dudas = Dudas::new(&listas);
        reparto(dudas.lotes, &|i| dudas.mirar(i));
        drop(listas);
        reparto(self.bandas.len(), &|i| {
            if let Ok(mut v) = self.bandas[i].lock() {
                self.pintar(i, &mut v, libre);
                self.talleres.con(|t| v.con(self.sitio(i), |b| luego(i, b, t)));
            }
        });
    }

    /// Termina y da lo pintado.
    pub fn capa(self, reparto: Reparto) -> Option<Capa> {
        self.todas(reparto, &|_| (), &|_, b, t| b.terminar(t));
        let (x0, y0, ancho, alto) = self.marco;
        let mut px = Vec::new();
        px.try_reserve_exact(ancho * alto).ok()?;
        for b in self.bandas {
            px.append(&mut b.into_inner().ok()?.px);
        }
        Some(Capa { x0, y0, ancho, alto, px })
    }

    /// Termina y da los bytes sobre blanco, como [`pintar_en_bytes`].
    pub fn bytes<const N: usize>(self, reparto: Reparto, libre: &(dyn Fn(Lista) + Sync)) -> Option<Vec<u8>> {
        let (_, _, ancho, alto) = self.marco;
        let mut sal = self.talleres.lienzo(ancho.checked_mul(alto)?.checked_mul(N)?)?;
        if sal.is_empty() {
            return Some(sal);
        }
        let trozos: Vec<Mutex<&mut [u8]>> = sal.chunks_mut(FILAS * ancho * N).map(Mutex::new).collect();
        self.todas(reparto, libre, &|i, b, t| {
            if let Ok(mut sal) = trozos[i].lock() {
                b.terminar_en::<N>(t, &mut sal);
            }
        });
        drop(trozos);
        Some(sal)
    }
}

/// Pinta las listas y da bytes sobre blanco: RGB con `N` = 3 y RGBA opaco con `N` = 4. Con `sin_costuras`, si hay
/// polígonos que comparten lados se pinta más fino. Cada banda se pasa a bytes en cuanto está, sin guardar la página
/// en coma flotante. `None` si no hay memoria.
pub fn pintar_en_bytes<const N: usize>(
    (x0, y0, ancho, alto): (usize, usize, usize, usize),
    listas: Listas,
    talleres: &Talleres,
    reparto: Reparto,
    sin_costuras: bool,
) -> Option<Vec<u8>> {
    const { assert!(N == 3 || N == 4) };
    let largo = ancho.checked_mul(alto)?.checked_mul(N)?;
    // Cada banda escribe toda su parte.
    let mut sal = talleres.lienzo(largo)?;
    if largo == 0 {
        return Some(sal);
    }
    let trozos: Vec<Mutex<&mut [u8]>> = sal.chunks_mut(FILAS * ancho * N).map(Mutex::new).collect();
    // Antes de las bandas, qué paths son simples: si se dejara para cuando hace falta, las bandas vecinas, que
    // suelen necesitar los mismos, se esperarían unas a otras.
    let dudas = Dudas::new(listas);
    let costuras = sin_costuras.then(|| plan_costuras(listas, y0, ancho, alto, FILAS)).flatten();
    reparto(dudas.lotes + trozos.len(), &|i| {
        let Some(i) = i.checked_sub(dudas.lotes) else { return dudas.mirar(i) };
        let Ok(mut sal) = trozos[i].lock() else {
            return;
        };
        let pinta = listas.iter().any(|l| !l.1.de(i).is_empty());
        if !pinta {
            return sal.fill(255); // blanca
        }
        let n = sal.len() / N;
        let fino = costuras
            .as_ref()
            .and_then(|(f, b)| b.get(i).copied().filter(|&x| x).map(|_| *f))
            .unwrap_or(1);
        talleres.con(|t| {
            let mut px = std::mem::take(&mut t.px);
            let mut pend = std::mem::take(&mut t.pend);
            if fino > 1 {
                let paso = (FILAS / fino).max(1);
                let m = Matriz::escala(fino as f64);
                for (j, sal) in sal.chunks_mut(paso * ancho * N).enumerate() {
                    let y = (y0 + i * FILAS + j * paso) * fino;
                    let n_out = sal.len() / N;
                    let n_sub = n_out * fino * fino;
                    if px.len() < n_sub {
                        px.resize(n_sub, [0.0; 4]);
                    }
                    let mut b = Banda::vacia_con(x0 * fino, y, ancho * fino, n_sub / (ancho * fino), &mut px[..n_sub], pend);
                    b.escala_fina = fino;
                    b.ejecutar_banda(t, listas, i, Some(&m));
                    b.terminar(t);
                    pend = b.pend;
                    reducir_slice(&mut px[..n_sub], ancho * fino, fino);
                    a_bytes::<N>(&px[..n_out], sal);
                }
                t.px = px;
                t.pend = pend;
                return;
            }
            let (y, alto) = (y0 + i * FILAS, n / ancho);
            px.resize(px.len().max(n), [0.0; 4]);
            let mut b = Banda::vacia_con(x0, y, ancho, alto, &mut px[..n], pend);
            b.ejecutar_banda(t, listas, i, None);
            b.terminar_en::<N>(t, &mut sal);
            t.pend = b.pend;
            t.px = px;
        });
    });
    drop(trozos);
    Some(sal)
}

/// Pinta las listas y da de cada píxel solo lo que diga `valor`: para las máscaras,
/// que así no pasan por una capa entera. `None` si no hay memoria.
pub fn pintar_en_factores(
    (x0, y0, ancho, alto): (usize, usize, usize, usize),
    listas: Listas,
    talleres: &Talleres,
    reparto: Reparto,
    valor: impl Fn(&Px) -> f32 + Sync,
) -> Option<Vec<f32>> {
    let largo = ancho.checked_mul(alto)?;
    Vec::<f32>::new().try_reserve_exact(largo).ok()?;
    let mut sal = vec![0.0f32; largo];
    if largo == 0 {
        return Some(sal);
    }
    let trozos: Vec<Mutex<&mut [f32]>> = sal.chunks_mut(FILAS * ancho).map(Mutex::new).collect();
    let dudas = Dudas::new(listas);
    reparto(dudas.lotes + trozos.len(), &|i| {
        let Some(i) = i.checked_sub(dudas.lotes) else { return dudas.mirar(i) };
        let Ok(mut sal) = trozos[i].lock() else { return };
        if listas.iter().all(|l| l.1.de(i).is_empty()) {
            return sal.fill(valor(&[0.0; 4]));
        }
        talleres.con(|t| {
            let mut px = std::mem::take(&mut t.px);
            let n = sal.len();
            if px.len() < n {
                px.resize(n, [0.0; 4]);
            }
            let mut b = Banda::vacia(x0, y0 + i * FILAS, ancho, n / ancho, &mut px[..n]);
            b.ejecutar_banda(t, listas, i, None);
            b.terminar(t);
            sal.iter_mut().zip(&px[..n]).for_each(|(s, p)| *s = valor(p));
            t.px = px;
        });
    });
    drop(trozos);
    Some(sal)
}

/// Rasterizador reutilizable de glifos a máscara `0..=255` sin crear `Lista` ni `Escaner` por glifo.
#[derive(Default)]
pub struct RasterGlifo {
    esc: Escaner,
}

impl RasterGlifo {
    /// Rasteriza `t` en `ancho × alto` píxeles (regla no nula). Si `vueltas != 0`, usa el camino simple `sumar()`.
    pub fn rasterizar(&mut self, t: &crate::Trayecto, ancho: usize, alto: usize, vueltas: i8) -> Option<Box<[u8]>> {
        self.esc.limpiar();
        self.esc.vueltas = vueltas as i32;
        let mut hay = false;
        let h = alto as f64;
        for (s, _) in t.subtrayectos() {
            if s.len() >= 3 {
                self.esc.poligono(s.iter().copied(), h);
                hay = true;
            }
        }
        if !hay {
            return None;
        }
        let mut cob = vec![0u8; ancho * alto];
        let mut algun = 0u8;
        self.esc.rellenar(ancho, alto, Regla::NoNulo, false, |f, x, c| match c {
            Trecho::Varios(v) => {
                let mut or = 0u8;
                for (d, &val) in cob[f * ancho + x..][..v.len()].iter_mut().zip(v) {
                    let b = if val <= 0.0 {
                        0
                    } else if val >= 1.0 {
                        255
                    } else {
                        (val * 255.0 + 0.5) as u8
                    };
                    *d = b;
                    or |= b;
                }
                algun |= or;
            }
            Trecho::Liso(n, val) => {
                let b = if val <= 0.0 {
                    0
                } else if val >= 1.0 {
                    255
                } else {
                    (val * 255.0 + 0.5) as u8
                };
                if b != 0 {
                    cob[f * ancho + x..][..n].fill(b);
                    algun = 1;
                }
            }
        });
        (algun != 0).then(|| cob.into_boxed_slice())
    }
}

/// Aristas de un path cualquiera, para quien quiera su cobertura sin lista.
pub fn cobertura_de(t: &crate::Trayecto, ancho: usize, alto: usize, regla: Regla) -> Vec<f32> {
    let mut v = vec![0.0; ancho * alto];
    let mut l = Lista::default();
    if let Some(g) = l.geo(t, regla) {
        let mut e = Escaner::default();
        for s in l.subs(&g) {
            e.poligono(s.iter().copied(), alto as f64);
        }
        e.rellenar(ancho, alto, regla, g.forma != Forma::General, |f, x, c| match c {
            Trecho::Varios(c) => v[f * ancho + x..][..c.len()].copy_from_slice(c),
            Trecho::Liso(n, c) => v[f * ancho + x..][..n].fill(c),
        });
    }
    v
}

#[cfg(test)]
mod pruebas_tiras {
    use super::*;

    fn pintar(inicio: f64) -> f32 {
        let mut lista = Lista::default();
        for (y0, y1, alfa) in [(inicio, 1.0, 0.75), (0.0, 0.5, 0.25)] {
            let p = [Punto::new(0.0, y0), Punto::new(8.0, y0), Punto::new(8.0, y1), Punto::new(0.0, y1)];
            let g = lista.geo_cuadrilatero(p, Regla::NoNulo);
            lista.ops.push(Op::Pintar(g, Tinta::lisa([0.0; 3], alfa)));
        }
        let mut px = [[1.0; 4]; 8];
        let mut b = Banda::new(0, 0, 8, 1, &mut px);
        let mut t = Taller::default();
        b.ejecutar(&mut t, &lista, Some(&[0, 1]), None);
        b.terminar(&mut t);
        px[3][0]
    }

    #[test]
    fn tiras_adyacentes_suman_areas_con_distinta_opacidad() {
        assert_eq!(pintar(0.5), 0.5);
    }

    #[test]
    fn tiras_solapadas_conservan_la_composicion_normal() {
        assert_eq!(pintar(0.0), (1.0 - 0.75) * (1.0 - 0.5 * 0.25));
    }

    #[test]
    fn traslacion_grande_no_oculta_un_borde_interior() {
        let mut lista = Lista::default();
        let mut tr = crate::Trayecto::new();
        tr.rectangulo(&Caja::new(0.0, -10.0, 20.0, 10.0));
        let g = lista.geo(&tr, Regla::NoNulo).expect("geometría");
        let mut px = [[0.0; 4]; 64];
        let b = Banda::new(0, 0, 8, 8, &mut px);
        // x original = x - y + f - e. En (0, 8) el borde entra una milésima.
        for delta in [-0.001, 0.001] {
            let m = Matriz::new(1.0, 0.0, 1e12, 1e12, 1e12, 1e12 + 8.0 + delta);
            assert!(!b.rect_contiene_ventana(&g, Some(&m), (0, 0, 8, 8)));
        }
        let m = Matriz::new(1.0, 0.0, 1e12, 1e12, 1e12, 1e12 + 9.0);
        assert!(b.rect_contiene_ventana(&g, Some(&m), (0, 0, 8, 8)));
    }

    #[test]
    fn rectangulo_girado_recorta_solo_si_no_contiene_la_ventana() {
        let mut lista = Lista::default();
        let mut tr = crate::Trayecto::new();
        tr.rectangulo(&Caja::new(-10.0, -10.0, 10.0, 10.0));
        let g = lista.geo(&tr, Regla::NoNulo).expect("rectángulo");
        let (s, c) = (0.3f64.sin(), 0.3f64.cos());
        let giro_grande = Matriz::new(2.0 * c, 2.0 * s, -2.0 * s, 2.0 * c, 4.0, 4.0);
        let giro_chico = Matriz::new(0.2 * c, 0.2 * s, -0.2 * s, 0.2 * c, 4.0, 4.0);
        let singular = Matriz::new(1.0, 0.0, 1.0, 0.0, 0.0, 0.0);

        let mut px = [[0.0; 4]; 64];
        let mut b = Banda::new(0, 0, 8, 8, &mut px);
        let mut t = Taller::default();
        // Contiene entera la banda 8×8: no debe crear ningún nivel de recorte.
        assert!(b.rect_contiene_ventana(&g, Some(&giro_grande), (0, 0, 8, 8)));
        let caja_g = b.caja_de(&g, Some(&giro_grande));
        b.recortar(&mut t, &lista, Some((&g, Regla::NoNulo)), &caja_g, Some(&giro_grande));
        assert!(b.niveles.is_empty());

        // No contiene las esquinas ni con matriz singular: vuelve al camino normal.
        assert!(!b.rect_contiene_ventana(&g, Some(&giro_chico), (0, 0, 8, 8)));
        assert!(!b.rect_contiene_ventana(&g, Some(&singular), (0, 0, 8, 8)));
        let caja_c = b.caja_de(&g, Some(&giro_chico));
        b.recortar(&mut t, &lista, Some((&g, Regla::NoNulo)), &caja_c, Some(&giro_chico));
        assert_eq!(b.niveles.len(), 1);
        b.pintar(&mut t, &lista, &g, Some(&giro_grande), &Tinta::lisa([1.0, 0.0, 0.0], 1.0));
        b.terminar(&mut t);
        // Centro pintado de rojo y esquina (0, 0) fuera del rectángulo chico.
        assert_eq!(px[4 * 8 + 4], [1.0, 0.0, 0.0, 1.0]);
        assert_eq!(px[0], [0.0; 4]);
    }
}
