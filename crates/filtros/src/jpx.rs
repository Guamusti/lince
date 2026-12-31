//! JPXDecode: JPEG 2000 parte 1 (ITU T.800), suelto o dentro de un fichero JP2.
//!
//! Da los canales de color (o, si se pide, el de opacidad) a 8 bits, entrelazados por filas. Se decodifica
//! tesela a tesela, pero la imagen se guarda entera porque las teselas pueden venir en cualquier orden.

use std::sync::Mutex;

use crate::mq::{Ctx, Mq};
use crate::{Cabecera, ErrorFiltro, Origen, Repartir, leer_todo};

/// Muestras de la imagen, entre todos los componentes.
const TOPE_MUESTRAS: u64 = 1 << 29;
/// Precintos y bloques de código de una tesela.
const TOPE_PIEZAS: usize = 1 << 24;
const TOPE_DATOS: usize = 1 << 30;

type R<T> = Result<T, ErrorFiltro>;

fn error<T>(s: &str) -> R<T> {
    Err(ErrorFiltro(format!("JPX: {s}")))
}

struct Lee<'a>(&'a [u8]);

impl<'a> Lee<'a> {
    fn tomar(&mut self, n: usize) -> R<&'a [u8]> {
        if n > self.0.len() {
            return error("datos cortados");
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn n(&mut self, n: usize) -> R<u32> {
        Ok(self.tomar(n)?.iter().fold(0, |a, &b| a << 8 | b as u32))
    }
    fn u8(&mut self) -> R<u32> {
        self.n(1)
    }
    fn u16(&mut self) -> R<u32> {
        self.n(2)
    }
    fn u32(&mut self) -> R<u32> {
        self.n(4)
    }
}

// --- Cabecera ---

#[derive(Clone, Copy)]
struct Componente {
    /// Con signo o sin él: al final se centran igual.
    bits: u32,
    dx: u32,
    dy: u32,
}

#[derive(Clone, Default)]
struct Tamano {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    tw: u32,
    th: u32,
    tx0: u32,
    ty0: u32,
    comps: Vec<Componente>,
}

impl Tamano {
    fn leer(d: &[u8]) -> R<Tamano> {
        let mut l = Lee(d);
        l.u16()?;
        let [x1, y1, x0, y0, tw, th, tx0, ty0] = {
            let mut v = [0; 8];
            for v in &mut v {
                *v = l.u32()?;
            }
            v
        };
        let n = l.u16()?;
        let mut comps = Vec::new();
        for _ in 0..n {
            let (s, dx, dy) = (l.u8()?, l.u8()?, l.u8()?);
            let c = Componente { bits: (s & 127) + 1, dx, dy };
            if dx == 0 || dy == 0 || c.bits > 38 {
                return error("componente imposible");
            }
            comps.push(c);
        }
        let bien = x1 > x0 && y1 > y0 && tw > 0 && th > 0 && tx0 <= x0 && ty0 <= y0;
        let dentro = tx0 as u64 + tw as u64 > x0 as u64 && ty0 as u64 + th as u64 > y0 as u64 && x1.max(y1) < 1 << 31;
        if !bien || !dentro || comps.is_empty() {
            return error("tamaño imposible");
        }
        Ok(Tamano { x0, y0, x1, y1, tw, th, tx0, ty0, comps })
    }

    /// Ancho y alto tras quitar `red` niveles.
    fn lados(&self, red: u32) -> (usize, usize) {
        let l = |a, b| (techo(b, red) - techo(a, red)) as usize;
        (l(self.x0, self.x1), l(self.y0, self.y1))
    }
}

/// Cómo está codificado un componente (COD o COC).
#[derive(Clone, Default)]
struct Estilo {
    niveles: u32,
    cbw: u32,
    cbh: u32,
    modo: u32,
    reversible: bool,
    precintos: Vec<(u32, u32)>,
}

impl Estilo {
    fn leer(l: &mut Lee, con_precintos: bool) -> R<Estilo> {
        let (niveles, cbw, cbh, modo, t) = (l.u8()?, l.u8()? + 2, l.u8()? + 2, l.u8()?, l.u8()?);
        if niveles > 32 || cbw > 10 || cbh > 10 || cbw + cbh > 12 {
            return error("estilo de codificación imposible");
        }
        let precintos = if con_precintos {
            (0..=niveles).map(|_| l.u8().map(|v| (v & 15, v >> 4))).collect::<R<_>>()?
        } else {
            vec![(15, 15); niveles as usize + 1]
        };
        if precintos.iter().skip(1).any(|p| p.0 == 0 || p.1 == 0) {
            return error("precinto imposible");
        }
        Ok(Estilo { niveles, cbw, cbh, modo, reversible: t == 1, precintos })
    }
}

/// Cuantización (QCD o QCC): exponente y mantisa por banda.
#[derive(Clone, Default)]
struct Cuantos {
    tipo: u32,
    guarda: u32,
    pasos: Vec<(u32, u32)>,
}

impl Cuantos {
    fn leer(l: &mut Lee) -> R<Cuantos> {
        let s = l.u8()?;
        let tipo = s & 31;
        let mut pasos = Vec::new();
        while !l.0.is_empty() {
            pasos.push(if tipo == 0 {
                (l.u8()? >> 3, 0)
            } else {
                let Ok(v) = l.u16() else { break };
                (v >> 11, v & 0x7ff)
            });
        }
        if pasos.is_empty() || tipo > 2 {
            return error("cuantización imposible");
        }
        Ok(Cuantos { tipo, guarda: s >> 5, pasos })
    }

    /// De la banda `i` (0 la baja, luego de tres en tres).
    fn de(&self, i: usize) -> R<(u32, u32)> {
        if self.tipo == 1 {
            let (e, m) = self.pasos[0];
            return Ok((e.saturating_sub((i.max(1) - 1) as u32 / 3), m));
        }
        self.pasos.get(i).copied().map_or_else(|| error("falta la cuantización de una banda"), Ok)
    }
}

/// Un tramo del orden de progresión.
#[derive(Clone)]
struct Tramo {
    r0: u32,
    c0: u32,
    capas: u32,
    r1: u32,
    c1: u32,
    orden: u32,
}

/// Lo que vale para una tesela.
#[derive(Clone, Default)]
struct Ajustes {
    orden: u32,
    capas: u32,
    mezcla: bool,
    /// Por componente; si lo dice él solo (COC, QCC), manda sobre lo común.
    estilos: Vec<(Estilo, bool)>,
    cuantos: Vec<(Cuantos, bool)>,
    roi: Vec<u32>,
    tramos: Vec<Tramo>,
}

impl Ajustes {
    fn new(n: usize) -> Ajustes {
        Ajustes { estilos: vec![Default::default(); n], cuantos: vec![Default::default(); n], roi: vec![0; n], ..Default::default() }
    }

    /// Los de una tesela, que parten de los generales.
    fn para_tesela(&self) -> Ajustes {
        let mut a = self.clone();
        a.estilos.iter_mut().for_each(|e| e.1 = false);
        a.cuantos.iter_mut().for_each(|e| e.1 = false);
        a
    }

    fn marcador(&mut self, m: u8, d: &[u8], primero: &mut bool) -> R<()> {
        let mut l = Lee(d);
        let n = self.estilos.len();
        let comp = |l: &mut Lee| -> R<usize> {
            let c = l.n(if n < 257 { 1 } else { 2 })? as usize;
            if c < n { Ok(c) } else { error("componente que no existe") }
        };
        match m {
            0x52 => {
                let s = l.u8()?;
                self.orden = l.u8()?;
                self.capas = l.u16()?;
                self.mezcla = l.u8()? != 0;
                let e = Estilo::leer(&mut l, s & 1 != 0)?;
                self.estilos.iter_mut().filter(|x| !x.1).for_each(|x| x.0 = e.clone());
            }
            0x53 => {
                let c = comp(&mut l)?;
                let s = l.u8()?;
                self.estilos[c] = (Estilo::leer(&mut l, s & 1 != 0)?, true);
            }
            0x5c => {
                let q = Cuantos::leer(&mut l)?;
                self.cuantos.iter_mut().filter(|x| !x.1).for_each(|x| x.0 = q.clone());
            }
            0x5d => {
                let c = comp(&mut l)?;
                self.cuantos[c] = (Cuantos::leer(&mut l)?, true);
            }
            0x5e => {
                let c = comp(&mut l)?;
                l.u8()?;
                self.roi[c] = l.u8()?.min(31);
            }
            0x5f => {
                // El primero de la tesela sustituye a los generales; los siguientes se añaden.
                if std::mem::take(primero) {
                    self.tramos.clear();
                }
                let k = if n < 257 { 1 } else { 2 };
                while l.0.len() >= 5 + 2 * k {
                    let (r0, c0) = (l.u8()?, l.n(k)?);
                    let (capas, r1, c1, orden) = (l.u16()?, l.u8()?, l.n(k)?, l.u8()?);
                    self.tramos.push(Tramo { r0, c0, capas, r1, c1: if c1 == 0 { 256 } else { c1 }, orden });
                }
            }
            _ => {}
        }
        Ok(())
    }
}

// --- Cajas de JP2 ---

/// Componente y, si pasa por la paleta, su columna.
type Canal = (usize, Option<usize>);

/// Lo que dice el envoltorio JP2 sobre los canales.
#[derive(Default)]
struct Envoltorio {
    /// Espacio enumerado, si lo dice.
    espacio: u32,
    /// Columnas de la paleta, ya a 8 bits.
    paleta: Vec<Vec<u8>>,
    mapa: Vec<Canal>,
    /// (canal, tipo, a qué color se asocia).
    canales: Vec<(usize, u32, u32)>,
}

impl Envoltorio {
    fn cajas(&mut self, d: &[u8]) -> R<()> {
        const TOPE_PROF_CAJAS: usize = 16;
        const TOPE_CAJAS: usize = 65_536;
        let mut pila: Vec<(&[u8], usize)> = vec![(d, 0)];
        let mut vistas = 0usize;
        while let Some((bloque, prof)) = pila.pop() {
            let mut l = Lee(bloque);
            while l.0.len() >= 8 {
                vistas += 1;
                if vistas > TOPE_CAJAS {
                    return Ok(());
                }
                let (n, tipo) = (l.u32()?, l.tomar(4)?);
                let largo = match n {
                    0 => l.0.len(),
                    1 => {
                        l.u32()?;
                        (l.u32()? as usize).saturating_sub(16)
                    }
                    n => (n as usize).saturating_sub(8),
                };
                let mut c = Lee(l.tomar(largo.min(l.0.len()))?);
                match tipo {
                    b"jp2h" if prof < TOPE_PROF_CAJAS => pila.push((c.0, prof + 1)),
                    b"colr" if self.espacio == 0 && c.u8()? == 1 => {
                        c.u16()?;
                        self.espacio = c.u32()?;
                    }
                    b"pclr" => {
                        let (n, k) = (c.u16()? as usize, c.u8()? as usize);
                        let bits = (0..k).map(|_| c.u8().map(|b| (b & 127) + 1)).collect::<R<Vec<_>>>()?;
                        let mut p = vec![Vec::with_capacity(n); k];
                        for _ in 0..n {
                            for (s, &b) in p.iter_mut().zip(&bits) {
                                s.push(a_8(c.n(b.div_ceil(8) as usize)?, b));
                            }
                        }
                        self.paleta = p;
                    }
                    b"cmap" => {
                        while c.0.len() >= 4 {
                            let (i, t, k) = (c.u16()? as usize, c.u8()?, c.u8()? as usize);
                            self.mapa.push((i, (t == 1).then_some(k)));
                        }
                    }
                    b"cdef" => {
                        c.u16()?;
                        while c.0.len() >= 6 {
                            self.canales.push((c.u16()? as usize, c.u16()?, c.u16()?));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Los canales de color en su orden y el de opacidad, de una imagen de `n` componentes. `pedidos`: cuántos
    /// colores quiere el PDF, o cero.
    fn reparto(&self, n: usize, pedidos: usize) -> (Vec<Canal>, Option<Canal>) {
        let columnas = self.paleta.len();
        let todos: Vec<_> = match (columnas, self.mapa.len()) {
            (1.., 1..) => self.mapa.clone(),
            (1.., 0) => (0..columnas).map(|c| (0, Some(c))).collect(),
            _ => (0..n).map(|c| (c, None)).collect(),
        };
        let vale = |c: &Canal| c.0 < n && c.1.is_none_or(|k| k < columnas);
        let de = |i: usize| todos.get(i).copied().filter(vale);
        if self.canales.is_empty() {
            let mut color: Vec<_> = todos.iter().copied().filter(vale).collect();
            // Un canal de más respecto a los colores que dice el espacio es la opacidad.
            let esperados = match self.espacio {
                _ if (1..=color.len()).contains(&pedidos) => pedidos,
                16 | 18 => 3,
                17 => 1,
                12 => 4,
                _ if color.len() == 2 => 1,
                _ => color.len(),
            };
            let alfa = (color.len() > esperados).then(|| color[esperados]);
            color.truncate(esperados);
            return (color, alfa);
        }
        let mut color: Vec<_> = self.canales.iter().filter(|c| c.1 == 0).map(|c| (c.2, c.0)).collect();
        color.sort();
        if pedidos > 0 {
            color.truncate(pedidos);
        }
        let alfa = self.canales.iter().find(|c| c.1 == 1 || c.1 == 2).and_then(|c| de(c.0));
        (color.into_iter().filter_map(|c| de(c.1)).collect(), alfa)
    }
}

fn a_8(v: u32, bits: u32) -> u8 {
    match bits {
        8 => v as u8,
        9.. => (v >> (bits - 8).min(31)).min(255) as u8,
        _ => ((v * 255 + (1 << bits) / 2) / ((1 << bits) - 1)).min(255) as u8,
    }
}

/// Separa el envoltorio del código.
fn abrir(d: &[u8]) -> R<(Envoltorio, &[u8])> {
    let mut e = Envoltorio::default();
    let Some(i) = d.windows(4).position(|w| w == [0xff, 0x4f, 0xff, 0x51]) else { return error("no hay imagen") };
    if d.get(4..8) == Some(b"jP  ") {
        // Una caja mal hecha no impide ver la imagen.
        let _ = e.cajas(&d[..i]);
    }
    Ok((e, &d[i..]))
}

/// Lee solo la cabecera principal.
pub fn cabecera_jpx(d: &[u8]) -> Option<Cabecera> {
    let (e, c) = abrir(d).ok()?;
    let (t, a, _) = principal(&mut Lee(c)).ok()?;
    let (ancho, alto) = t.lados(0);
    let canales = e.reparto(t.comps.len(), 0).0.len();
    let todos = if e.paleta.is_empty() { t.comps.len() } else { canales };
    Some(Cabecera { ancho, alto, canales, todos, jpx: true, niveles: a.estilos.iter().map(|e| e.0.niveles).min()? })
}

/// La cabecera principal, hasta la primera parte de tesela (ya sin su marcador): el tamaño, los ajustes
/// generales y las cabeceras de paquete que vengan aquí.
fn principal(l: &mut Lee) -> R<(Tamano, Ajustes, Vec<u8>)> {
    let mut t = Tamano::default();
    let mut generales = Ajustes::default();
    let mut ppm: Vec<(u8, &[u8])> = Vec::new();
    l.u16()?;
    loop {
        let m = l.u16()?;
        if m == 0xff90 {
            break;
        }
        if m >> 8 != 0xff {
            return error("marcador que no lo es");
        }
        let n = l.u16()? as usize;
        let s = l.tomar(n.saturating_sub(2))?;
        match m as u8 {
            0x51 => {
                t = Tamano::leer(s)?;
                generales = Ajustes::new(t.comps.len());
            }
            0x60 if !s.is_empty() => ppm.push((s[0], &s[1..])),
            m => generales.marcador(m, s, &mut true)?,
        }
    }
    if t.comps.is_empty() {
        return error("no dice su tamaño");
    }
    ppm.sort_by_key(|p| p.0);
    Ok((t, generales, ppm.iter().flat_map(|p| p.1.iter().copied()).collect()))
}

// --- Paquetes (anexo B) ---

/// Bits de las cabeceras de paquete y de los pases sin comprimir: tras un FF van solo siete.
struct Bits<'a> {
    d: &'a [u8],
    p: usize,
    b: u8,
    n: u32,
}

impl Bits<'_> {
    #[inline]
    fn bit(&mut self) -> u32 {
        if self.n == 0 {
            self.n = if self.b == 0xff { 7 } else { 8 };
            self.b = self.d.get(self.p).copied().unwrap_or(0);
            self.p += 1;
        }
        self.n -= 1;
        (self.b >> self.n & 1) as u32
    }
    fn bits(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| v << 1 | self.bit())
    }
    /// Acaba la cabecera; da dónde sigue.
    fn fin(self) -> usize {
        (self.p + (self.b == 0xff) as usize).min(self.d.len())
    }
}

/// Árbol de etiquetas (B.10.2).
struct Arbol {
    /// Ancho y comienzo de cada nivel, de las hojas a la raíz.
    niveles: Vec<(usize, usize)>,
    nodos: Vec<(u32, bool)>,
}

impl Arbol {
    fn new(mut w: usize, mut h: usize) -> Arbol {
        let (mut niveles, mut n) = (vec![], 0);
        while w * h > 0 {
            niveles.push((w, n));
            n += w * h;
            if w * h == 1 {
                break;
            }
            (w, h) = (w.div_ceil(2), h.div_ceil(2));
        }
        Arbol { niveles, nodos: vec![(0, false); n] }
    }

    /// Si el valor de la hoja es menor que `tope`, leyendo lo que haga falta para saberlo.
    fn menor(&mut self, x: usize, y: usize, tope: u32, b: &mut Bits) -> bool {
        let mut bajo = 0;
        let mut fijo = false;
        for (i, &(w, o)) in self.niveles.iter().enumerate().rev() {
            let n = &mut self.nodos[o + (y >> i) * w + (x >> i)];
            bajo = n.0.max(bajo);
            while bajo < tope && !n.1 {
                if b.bit() == 1 {
                    n.1 = true;
                } else {
                    bajo += 1;
                }
            }
            n.0 = bajo;
            fijo = n.1;
        }
        fijo && bajo < tope
    }
}

/// Un trozo de los datos de un bloque que se decodifica de un tirón.
struct Segmento {
    pasadas: u32,
    tope: u32,
    datos: Vec<(usize, usize)>,
}

/// Bloque de código, en coordenadas de su banda.
struct Bloque {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    incluido: bool,
    ceros: u32,
    lbloque: u32,
    pasadas: u32,
    segmentos: Vec<Segmento>,
}

struct Precinto {
    cw: usize,
    bloques: Vec<Bloque>,
    inclusion: Arbol,
    ceros: Arbol,
}

struct Banda {
    x0: u32,
    y0: u32,
    /// Dónde empieza en el plano del componente.
    ox: usize,
    oy: usize,
    /// 0 baja, 1 alta en horizontal, 2 alta en vertical, 3 en las dos.
    tipo: usize,
    /// Planos de bits y tamaño del paso.
    planos: u32,
    paso: f32,
    precintos: Vec<Precinto>,
}

struct Nivel {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    npx: usize,
    npy: usize,
    /// Capas ya leídas de cada precinto.
    capas: Vec<u32>,
    bandas: Vec<Banda>,
}

struct Pieza {
    niveles: Vec<Nivel>,
}

fn techo(v: u32, e: u32) -> u32 {
    ((v as u64 + (1u64 << e) - 1) >> e) as u32
}

impl Pieza {
    fn new(caja: [u32; 4], c: &Componente, e: &Estilo, q: &Cuantos, roi: u32, piezas: &mut usize) -> R<Pieza> {
        let [x0, y0] = [caja[0].div_ceil(c.dx), caja[1].div_ceil(c.dy)];
        let [x1, y1] = [caja[2].div_ceil(c.dx), caja[3].div_ceil(c.dy)];
        let mut niveles: Vec<Nivel> = Vec::new();
        let nl = e.niveles;
        for r in 0..=nl {
            let k = nl - r;
            let (rx0, ry0, rx1, ry1) = (techo(x0, k), techo(y0, k), techo(x1, k), techo(y1, k));
            let (px, py) = e.precintos[r as usize];
            let cuantos = |a: u32, b: u32, p: u32| if b > a { (techo(b, p) - (a >> p)) as usize } else { 0 };
            let (npx, npy) = (cuantos(rx0, rx1, px), cuantos(ry0, ry1, py));
            let alta = (r > 0) as u32;
            let (bpx, bpy) = (px - alta, py - alta);
            let (cbw, cbh) = (e.cbw.min(bpx), e.cbh.min(bpy));
            let total = npx.saturating_mul(npy);
            *piezas = piezas.saturating_add(total);
            if *piezas > TOPE_PIEZAS {
                return error("demasiados precintos");
            }
            // Tamaño de la banda baja, que es el nivel anterior.
            let (lw, lh) = niveles.last().map_or((0, 0), |n| ((n.x1 - n.x0) as usize, (n.y1 - n.y0) as usize));
            let mut bandas = Vec::new();
            for tipo in if r == 0 { 0..1 } else { 1..4usize } {
                let nb = k + alta;
                let (xo, yo) = ((tipo & 1) as u64, (tipo >> 1) as u64);
                // La banda: las muestras de una de cada 2^nb, desplazadas media.
                let lado = |v: u32, o: u64| {
                    let des = if nb == 0 { 0 } else { o << (nb - 1) };
                    ((v as u64 + (1u64 << nb) - 1).saturating_sub(des) >> nb) as u32
                };
                let (bx0, by0, bx1, by1) = (lado(x0, xo), lado(y0, yo), lado(x1, xo), lado(y1, yo));
                let (exp, mant) = q.de(if r == 0 { 0 } else { (r as usize - 1) * 3 + tipo })?;
                let ganancia = [0, 1, 1, 2][tipo];
                let paso = if e.reversible {
                    1.0
                } else {
                    2f32.powi(c.bits as i32 + ganancia - exp as i32) * (1.0 + mant as f32 / 2048.0)
                };
                let mut precintos = Vec::with_capacity(total);
                for p in 0..total {
                    let (i, j) = ((p % npx) as u64, (p / npx) as u64);
                    let corte = |a0: u32, i: u64, p: u32, b0: u32, b1: u32| {
                        let ini = ((a0 >> (p + alta)) as u64 + i) << p;
                        (ini.max(b0 as u64).min(b1 as u64) as u32, (ini + (1 << p)).min(b1 as u64).max(b0 as u64) as u32)
                    };
                    let (qx0, qx1) = corte(rx0, i, bpx, bx0, bx1);
                    let (qy0, qy1) = corte(ry0, j, bpy, by0, by1);
                    let (mut cw, mut ch) = (0, 0);
                    if qx1 > qx0 && qy1 > qy0 {
                        cw = (techo(qx1, cbw) - (qx0 >> cbw)) as usize;
                        ch = (techo(qy1, cbh) - (qy0 >> cbh)) as usize;
                    }
                    *piezas = piezas.saturating_add(cw * ch);
                    if *piezas > TOPE_PIEZAS {
                        return error("demasiados bloques");
                    }
                    let bloques = (0..cw * ch)
                        .map(|n| {
                            let (a, b) = ((qx0 >> cbw) + (n % cw) as u32, (qy0 >> cbh) + (n / cw) as u32);
                            Bloque {
                                x0: (a << cbw).max(qx0),
                                y0: (b << cbh).max(qy0),
                                x1: ((a + 1) << cbw).min(qx1),
                                y1: ((b + 1) << cbh).min(qy1),
                                incluido: false,
                                ceros: 0,
                                lbloque: 3,
                                pasadas: 0,
                                segmentos: vec![],
                            }
                        })
                        .collect();
                    precintos.push(Precinto { cw, bloques, inclusion: Arbol::new(cw, ch), ceros: Arbol::new(cw, ch) });
                }
                bandas.push(Banda {
                    x0: bx0,
                    y0: by0,
                    ox: if tipo & 1 != 0 { lw } else { 0 },
                    oy: if tipo & 2 != 0 { lh } else { 0 },
                    tipo,
                    planos: (q.guarda + exp + roi).saturating_sub(1),
                    paso,
                    precintos,
                });
            }
            niveles.push(Nivel { x0: rx0, y0: ry0, x1: rx1, y1: ry1, npx, npy, capas: vec![0; total], bandas });
        }
        Ok(Pieza { niveles })
    }
}

/// Lee un paquete; `cab` son las cabeceras si van aparte. Da `false` si se acabaron los datos.
fn paquete(
    n: &mut Nivel,
    p: usize,
    modo: u32,
    d: &[u8],
    pos: &mut usize,
    cab: &mut Option<(&[u8], usize)>,
    trae: &mut Vec<(usize, usize, usize, usize)>,
) -> bool {
    let capa = n.capas[p];
    n.capas[p] += 1;
    if d[*pos..].starts_with(&[0xff, 0x91]) {
        *pos = (*pos + 6).min(d.len());
    }
    let (fuente, ini) = match cab {
        Some((c, q)) => (*c, *q),
        None => (d, *pos),
    };
    if ini >= fuente.len() {
        return false;
    }
    let mut b = Bits { d: fuente, p: ini, b: 0, n: 0 };
    // Qué trozos trae: banda, bloque, segmento y bytes.
    trae.clear();
    if b.bit() == 1 {
        for (ib, banda) in n.bandas.iter_mut().enumerate() {
            let q = &mut banda.precintos[p];
            for (ic, c) in q.bloques.iter_mut().enumerate() {
                let (x, y) = (ic % q.cw, ic / q.cw);
                if c.incluido {
                    if b.bit() == 0 {
                        continue;
                    }
                } else {
                    if !q.inclusion.menor(x, y, capa + 1, &mut b) {
                        continue;
                    }
                    c.incluido = true;
                    while !q.ceros.menor(x, y, c.ceros + 1, &mut b) {
                        c.ceros += 1;
                        if c.ceros > 80 || b.p > fuente.len() {
                            return false;
                        }
                    }
                }
                let mut nuevas = 1 + b.bit();
                if nuevas == 2 {
                    nuevas += b.bit();
                    if nuevas == 3 {
                        nuevas += b.bits(2);
                        if nuevas == 6 {
                            nuevas += b.bits(5);
                            if nuevas == 37 {
                                nuevas += b.bits(7);
                            }
                        }
                    }
                }
                while b.bit() == 1 {
                    c.lbloque += 1;
                    if c.lbloque > 32 {
                        return false;
                    }
                }
                while nuevas > 0 {
                    if c.segmentos.last().is_none_or(|s| s.pasadas >= s.tope) {
                        let t = c.pasadas;
                        let tope = match modo {
                            m if m & 4 != 0 => 1,
                            m if m & 1 != 0 && t < 10 => 10 - t,
                            m if m & 1 != 0 => [2, 1, 1][(t as usize - 10) % 3],
                            _ => u32::MAX,
                        };
                        c.segmentos.push(Segmento { pasadas: 0, tope, datos: vec![] });
                    }
                    let is = c.segmentos.len() - 1;
                    let s = &mut c.segmentos[is];
                    let k = nuevas.min(s.tope - s.pasadas);
                    let largo = b.bits((c.lbloque + k.ilog2()).min(32));
                    s.pasadas += k;
                    c.pasadas += k;
                    nuevas -= k;
                    trae.push((ib, ic, is, largo as usize));
                }
            }
        }
    }
    let cortado = b.p > fuente.len();
    let mut fin = b.fin();
    if fuente[fin..].starts_with(&[0xff, 0x92]) {
        fin += 2;
    }
    match cab {
        Some((_, q)) => *q = fin,
        None => *pos = fin,
    }
    if cortado {
        return false;
    }
    for &(ib, ic, is, largo) in trae.iter() {
        let hasta = pos.saturating_add(largo).min(d.len());
        if hasta > *pos {
            n.bandas[ib].precintos[p].bloques[ic].segmentos[is].datos.push((*pos, hasta));
        }
        *pos = hasta;
    }
    true
}

/// Lee todos los paquetes de una tesela en el orden que toque.
fn paquetes(ps: &mut [Pieza], t: &Tamano, a: &Ajustes, d: &[u8], cab: Option<&[u8]>, caja: [u32; 4], red: u32) {
    let todo = [Tramo { r0: 0, c0: 0, capas: a.capas, r1: 33, c1: u32::MAX, orden: a.orden }];
    let tramos = if a.tramos.is_empty() { &todo[..] } else { &a.tramos };
    // En RLCP sin POC los niveles de resolución van de menor a mayor: basta leer hasta el último necesario.
    let tope_r = if a.tramos.is_empty() && a.orden == 1 && red > 0 {
        ps.iter().map(|p| p.niveles.len().saturating_sub(red as usize)).max().unwrap_or(0)
    } else {
        usize::MAX
    };
    let mut pos = 0;
    let mut cab = cab.map(|c| (c, 0));
    let mut trae = Vec::new();
    for tr in tramos {
        // Todos los precintos del tramo, ordenados por su clave: (clave, componente, nivel, precinto).
        let mut v: Vec<([u64; 5], usize, usize, usize)> = Vec::new();
        for (ic, p) in ps.iter().enumerate().take(tr.c1 as usize).skip(tr.c0 as usize) {
            let (c, e) = (&t.comps[ic], &a.estilos[ic].0);
            for (ir, n) in p.niveles.iter().enumerate().take((tr.r1 as usize).min(tope_r)).skip(tr.r0 as usize) {
                let k = e.niveles - ir as u32;
                let (px, py) = e.precintos[ir];
                for q in 0..n.npx * n.npy {
                    // Esquina en la rejilla de referencia, sin salirse de la tesela.
                    let sitio = |a0: u32, i: usize, p: u32, d: u32, t0: u32| {
                        let v = ((((a0 >> p) as u128 + i as u128) << p) << k) * d as u128;
                        v.clamp(t0 as u128, 1 << 62) as u64
                    };
                    let x = sitio(n.x0, q % n.npx, px, c.dx, caja[0]);
                    let y = sitio(n.y0, q / n.npx, py, c.dy, caja[1]);
                    let (c, r, w) = (ic as u64, ir as u64, q as u64);
                    let clave = match tr.orden {
                        0 | 1 => [r, c, w, 0, 0],
                        2 => [r, y, x, c, w],
                        3 => [y, x, c, r, w],
                        _ => [c, y, x, r, w],
                    };
                    v.push((clave, ic, ir, q));
                }
            }
        }
        v.sort_unstable();
        // Las capas van por fuera de todo, de cada nivel o de cada precinto.
        let mut grupo = |g: &[([u64; 5], usize, usize, usize)]| {
            (0..tr.capas.min(a.capas)).all(|l| {
                g.iter().all(|&(_, ic, ir, q)| {
                    let n = &mut ps[ic].niveles[ir];
                    // Puede haber salido ya en un tramo anterior.
                    n.capas[q] > l || paquete(n, q, a.estilos[ic].0.modo, d, &mut pos, &mut cab, &mut trae)
                })
            })
        };
        let sigue = match tr.orden {
            0 => grupo(&v),
            1 => v.chunk_by(|a, b| a.0[0] == b.0[0]).all(grupo),
            _ => v.chunks(1).all(grupo),
        };
        if !sigue {
            return;
        }
    }
}

// --- Bloques de código (anexo D) ---

// Vecinos significativos (hacia dónde está el vecino) y signo de los cuatro directos.
const E: u16 = 1;
const O: u16 = 2;
const N: u16 = 4;
const S: u16 = 8;
const NE: u16 = 16;
const NO: u16 = 32;
const SE: u16 = 64;
const SO: u16 = 128;
const VECINOS: u16 = 255;
/// El signo de cada vecino directo está ocho bits más arriba.
const SIGNO: u32 = 8;
const SIG: u16 = 1 << 12;
const REFINADO: u16 = 1 << 13;
const VISTO: u16 = 1 << 14;
/// Lo que se tapa en la última fila de una franja con el contexto causal.
const SUR: u16 = S | SE | SO | S << SIGNO;

/// Contexto de significación por tipo de banda y vecinos (tabla D.1).
const CEROS: [[u8; 256]; 4] = {
    let mut t = [[0; 256]; 4];
    let mut b = 0;
    while b < 4 {
        let mut f = 0;
        while f < 256 {
            let v = f as u16;
            let (mut h, mut u) = ((v & (E | O)).count_ones(), (v & (N | S)).count_ones());
            let d = (v & (NE | NO | SE | SO)).count_ones();
            if b == 1 {
                (h, u) = (u, h);
            }
            t[b][f] = if b == 3 {
                match (d, h + u) {
                    (3.., _) => 8,
                    (2, 1..) => 7,
                    (2, 0) => 6,
                    (1, 2..) => 5,
                    (1, 1) => 4,
                    (1, 0) => 3,
                    (0, 2..) => 2,
                    (0, x) => x as u8,
                }
            } else {
                match (h, u, d) {
                    (2.., _, _) => 8,
                    (1, 1.., _) => 7,
                    (1, 0, 1..) => 6,
                    (1, 0, 0) => 5,
                    (0, 2.., _) => 4,
                    (0, 1, _) => 3,
                    (0, 0, 2..) => 2,
                    (0, 0, x) => x as u8,
                }
            };
            f += 1;
        }
        b += 1;
    }
    t
};

/// Contexto del signo y si se invierte (tabla D.3), precalculado por los 4 vecinos directos y sus 4 signos.
const SIGNOS: [(u8, u8); 256] = {
    let mut t = [(0, 0); 256];
    let mut i = 0;
    while i < 256 {
        let s = i as u16;
        let ve = if s & E == 0 { 0i32 } else if s & (E << 4) != 0 { -1 } else { 1 };
        let vo = if s & O == 0 { 0i32 } else if s & (O << 4) != 0 { -1 } else { 1 };
        let vn = if s & N == 0 { 0i32 } else if s & (N << 4) != 0 { -1 } else { 1 };
        let vs = if s & S == 0 { 0i32 } else if s & (S << 4) != 0 { -1 } else { 1 };
        let h = (ve + vo).signum();
        let u = (vn + vs).signum();
        let (h, u, x) = if h < 0 || (h == 0 && u < 0) { (-h, -u, 1) } else { (h, u, 0) };
        t[i] = ((9 + if h == 1 { 3 + u } else { u }) as u8, x);
        i += 1;
    }
    t
};

#[inline(always)]
fn signo_de(f: u16) -> (usize, u32) {
    let (c, x) = SIGNOS[((f & 15) | ((f >> 4) & 0xf0)) as usize];
    (c as usize, x as u32)
}

enum Entropia<'a> {
    Mq(Mq<'a>),
    Cruda(Bits<'a>),
}

/// Memoria de trabajo para un bloque y buffers temporales de síntesis reutilizados entre teselas.
#[derive(Default)]
struct Trabajo {
    w: usize,
    h: usize,
    paso: usize,
    f: Vec<u16>,
    /// El doble del valor absoluto, con la mitad del paso que falta por saber; el signo, arriba.
    v: Vec<u32>,
    datos: Vec<u8>,
    tmp_i32: Vec<i32>,
    tmp_f32: Vec<f32>,
}

const CTX_INICIO: [Ctx; 19] = {
    let mut c = [0; 19];
    c[0] = 4 * 2;
    c[17] = 3 * 2;
    c[18] = 46 * 2;
    c
};

impl Trabajo {
    #[inline(always)]
    fn enciende(&mut self, i: usize, k: usize, neg: u32, uno: u32) {
        let (p, f) = (self.paso, &mut self.f);
        if i < p + 1 || i + p + 1 >= f.len() {
            return;
        }
        let s = 1 + ((neg as u16) << SIGNO);
        f[i] |= SIG;
        f[i - 1] |= E * s;
        f[i + 1] |= O * s;
        f[i - p] |= S * s;
        f[i + p] |= N * s;
        f[i - p - 1] |= SE;
        f[i - p + 1] |= SO;
        f[i + p - 1] |= NE;
        f[i + p + 1] |= NO;
        self.v[k] = uno | uno >> 1 | neg << 31;
    }

    #[inline(always)]
    fn signo(m: &mut Mq, cx: &mut [Ctx; 19], f: u16) -> u32 {
        let (c, x) = signo_de(f);
        m.bit(&mut cx[c]) as u32 ^ x
    }

    fn significacion_mq<const CAUSAL: bool>(
        &mut self,
        m: &mut Mq,
        cx: &mut [Ctx; 19],
        tabla: &[u8; 256],
        uno: u32,
    ) {
        let (w, h, p) = (self.w, self.h, self.paso);
        for y0 in (0..h).step_by(4) {
            if y0 + 4 <= h {
                let base = (y0 + 1) * p + 1;
                let (i1_off, i2_off, i3_off) = (p, 2 * p, 3 * p);
                for x in 0..w {
                    let i0 = base + x;
                    let f0 = self.f[i0];
                    let f1 = self.f[i0 + i1_off];
                    let f2 = self.f[i0 + i2_off];
                    let f3 = if CAUSAL { self.f[i0 + i3_off] & !SUR } else { self.f[i0 + i3_off] };
                    // Si ningún píxel de la columna tiene vecinos significativos o los 4 ya son significativos, se salta.
                    if (f0 | f1 | f2 | f3) & VECINOS == 0 || (f0 & f1 & f2 & f3) & SIG != 0 {
                        continue;
                    }
                    for k in 0..4 {
                        let i = i0 + k * p;
                        let mut f = self.f[i];
                        if CAUSAL && k == 3 {
                            f &= !SUR;
                        }
                        if f & SIG != 0 || f & VECINOS == 0 {
                            continue;
                        }
                        if m.bit(&mut cx[tabla[(f & VECINOS) as usize] as usize]) == 1 {
                            let neg = Self::signo(m, cx, f);
                            self.enciende(i, (y0 + k) * w + x, neg, uno);
                        }
                        self.f[i] |= VISTO;
                    }
                }
            } else {
                for x in 0..w {
                    for y in y0..h {
                        let i = (y + 1) * p + x + 1;
                        let f = self.f[i];
                        if f & SIG != 0 || f & VECINOS == 0 {
                            continue;
                        }
                        if m.bit(&mut cx[tabla[(f & VECINOS) as usize] as usize]) == 1 {
                            let neg = Self::signo(m, cx, f);
                            self.enciende(i, y * w + x, neg, uno);
                        }
                        self.f[i] |= VISTO;
                    }
                }
            }
        }
    }

    fn significacion_cruda(&mut self, b: &mut Bits, uno: u32, causal: bool) {
        let (w, h, p) = (self.w, self.h, self.paso);
        for y0 in (0..h).step_by(4) {
            for x in 0..w {
                for y in y0..(y0 + 4).min(h) {
                    let i = (y + 1) * p + x + 1;
                    let mut f = self.f[i];
                    if causal && y == y0 + 3 {
                        f &= !SUR;
                    }
                    if f & SIG != 0 || f & VECINOS == 0 {
                        continue;
                    }
                    if b.bit() == 1 {
                        let neg = b.bit();
                        self.enciende(i, y * w + x, neg, uno);
                    }
                    self.f[i] |= VISTO;
                }
            }
        }
    }

    fn refinamiento_mq<const CAUSAL: bool>(&mut self, m: &mut Mq, cx: &mut [Ctx; 19], uno: u32) {
        let (w, h, p) = (self.w, self.h, self.paso);
        let medio = uno >> 1;
        for y0 in (0..h).step_by(4) {
            if y0 + 4 <= h {
                let base = (y0 + 1) * p + 1;
                let (i1_off, i2_off, i3_off) = (p, 2 * p, 3 * p);
                for x in 0..w {
                    let i0 = base + x;
                    if (self.f[i0] | self.f[i0 + i1_off] | self.f[i0 + i2_off] | self.f[i0 + i3_off]) & SIG == 0 {
                        continue;
                    }
                    for k in 0..4 {
                        let i = i0 + k * p;
                        let mut f = self.f[i];
                        if f & (SIG | VISTO) != SIG {
                            continue;
                        }
                        if CAUSAL && k == 3 {
                            f &= !SUR;
                        }
                        let c = if f & REFINADO != 0 { 16 } else { 14 + (f & VECINOS != 0) as usize };
                        let bit = m.bit(&mut cx[c]);
                        let v = &mut self.v[(y0 + k) * w + x];
                        *v = if bit == 1 { *v + medio } else { *v - medio };
                        self.f[i] |= REFINADO;
                    }
                }
            } else {
                for x in 0..w {
                    for y in y0..h {
                        let i = (y + 1) * p + x + 1;
                        let f = self.f[i];
                        if f & (SIG | VISTO) != SIG {
                            continue;
                        }
                        let c = if f & REFINADO != 0 { 16 } else { 14 + (f & VECINOS != 0) as usize };
                        let bit = m.bit(&mut cx[c]);
                        let v = &mut self.v[y * w + x];
                        *v = if bit == 1 { *v + medio } else { *v - medio };
                        self.f[i] |= REFINADO;
                    }
                }
            }
        }
    }

    fn refinamiento_cruda(&mut self, b: &mut Bits, uno: u32) {
        let (w, h, p) = (self.w, self.h, self.paso);
        let medio = uno >> 1;
        for y0 in (0..h).step_by(4) {
            for x in 0..w {
                for y in y0..(y0 + 4).min(h) {
                    let i = (y + 1) * p + x + 1;
                    let f = self.f[i];
                    if f & (SIG | VISTO) != SIG {
                        continue;
                    }
                    let v = &mut self.v[y * w + x];
                    *v = if b.bit() == 1 { *v + medio } else { *v - medio };
                    self.f[i] |= REFINADO;
                }
            }
        }
    }

    fn limpieza<const CAUSAL: bool>(
        &mut self,
        m: &mut Mq,
        cx: &mut [Ctx; 19],
        tabla: &[u8; 256],
        uno: u32,
    ) {
        let (w, h, p) = (self.w, self.h, self.paso);
        let (i1_off, i2_off, i3_off) = (p, 2 * p, 3 * p);
        for y0 in (0..h).step_by(4) {
            if y0 + 4 <= h {
                let base = (y0 + 1) * p + 1;
                let mut x = 0;
                while x < w {
                    let i0 = base + x;
                    let abajo = if CAUSAL { self.f[i0 + i3_off] & !SUR } else { self.f[i0 + i3_off] };
                    if (self.f[i0] | self.f[i0 + i1_off] | self.f[i0 + i2_off] | abajo) & (VECINOS | SIG | VISTO) == 0 {
                        // Cuenta columnas seguidas sin vecinos ni marcas y las salta en O(1) con MQ.
                        let mut run = 1;
                        while x + run < w {
                            let j = base + x + run;
                            let ab = if CAUSAL { self.f[j + i3_off] & !SUR } else { self.f[j + i3_off] };
                            if (self.f[j] | self.f[j + i1_off] | self.f[j + i2_off] | ab) & (VECINOS | SIG | VISTO) != 0 {
                                break;
                            }
                            run += 1;
                        }
                        let saltados = m.saltar_ceros(&mut cx[17], run);
                        x += saltados;
                        if saltados == run {
                            continue;
                        }
                        if m.bit(&mut cx[17]) == 0 {
                            x += 1;
                            continue;
                        }
                        let mut k = ((m.bit(&mut cx[18]) as usize) << 1) | (m.bit(&mut cx[18]) as usize);
                        let i0 = base + x;
                        let mut ya = true;
                        while k < 4 {
                            let i = i0 + k * p;
                            let mut f = self.f[i];
                            if CAUSAL && k == 3 {
                                f &= !SUR;
                            }
                            if f & (SIG | VISTO) != 0 {
                                if f & VISTO != 0 {
                                    self.f[i] &= !VISTO;
                                }
                            } else if std::mem::take(&mut ya)
                                || m.bit(&mut cx[tabla[(f & VECINOS) as usize] as usize]) == 1
                            {
                                let neg = Self::signo(m, cx, f);
                                self.enciende(i, (y0 + k) * w + x, neg, uno);
                            }
                            k += 1;
                        }
                        x += 1;
                        continue;
                    }
                    for k in 0..4 {
                        let i = i0 + k * p;
                        let mut f = self.f[i];
                        if CAUSAL && k == 3 {
                            f &= !SUR;
                        }
                        if f & (SIG | VISTO) != 0 {
                            if f & VISTO != 0 {
                                self.f[i] &= !VISTO;
                            }
                        } else if m.bit(&mut cx[tabla[(f & VECINOS) as usize] as usize]) == 1 {
                            let neg = Self::signo(m, cx, f);
                            self.enciende(i, (y0 + k) * w + x, neg, uno);
                        }
                    }
                    x += 1;
                }
            } else {
                for x in 0..w {
                    for y in y0..h {
                        let i = (y + 1) * p + x + 1;
                        let f = self.f[i];
                        if f & (SIG | VISTO) != 0 {
                            if f & VISTO != 0 {
                                self.f[i] &= !VISTO;
                            }
                        } else if m.bit(&mut cx[tabla[(f & VECINOS) as usize] as usize]) == 1 {
                            let neg = Self::signo(m, cx, f);
                            self.enciende(i, y * w + x, neg, uno);
                        }
                    }
                }
            }
        }
    }

    fn bloque(&mut self, c: &Bloque, b: &Banda, modo: u32, d: &[u8]) {
        (self.w, self.h) = ((c.x1 - c.x0) as usize, (c.y1 - c.y0) as usize);
        self.paso = self.w + 2;
        let nf = self.paso * (self.h + 2);
        self.f.clear();
        self.f.resize(nf, 0);
        let nv = self.w * self.h;
        self.v.clear();
        self.v.resize(nv, 0);
        // Un plano que no cabe en 32 bits no puede venir de una imagen de verdad.
        let Some(alto) = b.planos.checked_sub(c.ceros + 1).filter(|&p| p < 30) else { return };
        let mut cx = CTX_INICIO;
        let (causal, tabla) = (modo & 8 != 0, &CEROS[b.tipo]);
        let mut t = 0u32;
        for s in &c.segmentos {
            let mut guardados = None;
            let tramo: &[u8] = if let &[(a, b)] = s.datos.as_slice() {
                &d[a..b]
            } else {
                let mut datos = std::mem::take(&mut self.datos);
                datos.clear();
                s.datos.iter().for_each(|&(a, b)| datos.extend_from_slice(&d[a..b]));
                guardados = Some(datos);
                guardados.as_deref().unwrap_or(&[])
            };
            let vacio = tramo.is_empty();
            // Con los datos cortados, lo que no ha llegado se deja como está.
            if !vacio {
                let cruda = modo & 1 != 0 && t >= 10 && (t - 10) % 3 != 2;
                let mut e = if cruda {
                    Entropia::Cruda(Bits { d: tramo, p: 0, b: 0, n: 0 })
                } else {
                    Entropia::Mq(Mq::new(tramo))
                };
                for t in t..t + s.pasadas {
                    let Some(plano) = alto.checked_sub(t.div_ceil(3)) else { break };
                    let uno = 2u32 << plano;
                    match ((t + 2) % 3, &mut e) {
                        (0, Entropia::Mq(m)) => {
                            if causal {
                                self.significacion_mq::<true>(m, &mut cx, tabla, uno);
                            } else {
                                self.significacion_mq::<false>(m, &mut cx, tabla, uno);
                            }
                        }
                        (0, Entropia::Cruda(b)) => self.significacion_cruda(b, uno, causal),
                        (1, Entropia::Mq(m)) => {
                            if causal {
                                self.refinamiento_mq::<true>(m, &mut cx, uno);
                            } else {
                                self.refinamiento_mq::<false>(m, &mut cx, uno);
                            }
                        }
                        (1, Entropia::Cruda(b)) => self.refinamiento_cruda(b, uno),
                        (_, Entropia::Mq(m)) => {
                            if causal {
                                self.limpieza::<true>(m, &mut cx, tabla, uno);
                            } else {
                                self.limpieza::<false>(m, &mut cx, tabla, uno);
                            }
                            if modo & 32 != 0 {
                                // Símbolo de segmentación: 1010.
                                (0..4).for_each(|_| _ = m.bit(&mut cx[18]));
                            }
                        }
                        _ => {}
                    }
                    if modo & 2 != 0 {
                        cx = CTX_INICIO;
                    }
                }
            }
            t += s.pasadas;
            if let Some(datos) = guardados {
                self.datos = datos;
            }
            if vacio {
                // Un segmento puede no ocupar nada si solo dice ceros, pero sin él no se sabe seguir.
                if modo & 5 == 0 {
                    return;
                }
                self.f.iter_mut().for_each(|f| *f &= !VISTO);
            }
        }
    }
}

// --- Ondículas (anexo F) ---

trait Muestra: Copy + Default {
    /// De un coeficiente al doble, con su signo aparte.
    fn de(v: u32, neg: bool, paso: f32) -> Self;
    fn mitad(self) -> Self;
    /// Deshacen la elevación: si van sobre las altas, y su factor.
    const PASOS: &'static [(bool, f32)];
    /// d += k · (a + b), o su versión entera.
    fn elevar(d: &mut [Self], a: &[Self], b: &[Self], k: f32);
    /// Escalas de bajas y altas.
    const ESCALA: Option<(f32, f32)>;
    fn escalar(d: &mut [Self], k: f32);
}

impl Muestra for i32 {
    fn de(v: u32, neg: bool, _: f32) -> i32 {
        let v = (v >> 1) as i32;
        if neg { -v } else { v }
    }
    fn mitad(self) -> i32 {
        self >> 1
    }
    const PASOS: &'static [(bool, f32)] = &[(false, -0.25), (true, 0.5)];
    fn elevar(d: &mut [i32], a: &[i32], b: &[i32], k: f32) {
        if k < 0.0 {
            d.iter_mut().zip(a).zip(b).for_each(|((d, &a), &b)| *d = d.wrapping_sub(a.wrapping_add(b).wrapping_add(2) >> 2));
        } else {
            d.iter_mut().zip(a).zip(b).for_each(|((d, &a), &b)| *d = d.wrapping_add(a.wrapping_add(b) >> 1));
        }
    }
    const ESCALA: Option<(f32, f32)> = None;
    fn escalar(_: &mut [i32], _: f32) {}
}

impl Muestra for f32 {
    fn de(v: u32, neg: bool, paso: f32) -> f32 {
        let v = v as f32 * 0.5 * paso;
        if neg { -v } else { v }
    }
    fn mitad(self) -> f32 {
        self * 0.5
    }
    const PASOS: &'static [(bool, f32)] =
        &[(false, -0.443_506_85), (true, -0.882_911_1), (false, 0.052_980_12), (true, 1.586_134_3)];
    fn elevar(d: &mut [f32], a: &[f32], b: &[f32], k: f32) {
        d.iter_mut().zip(a).zip(b).for_each(|((d, &a), &b)| *d += k * (a + b));
    }
    const ESCALA: Option<(f32, f32)> = Some((1.230_174_1, 1.0 / 1.230_174_1));
    fn escalar(d: &mut [f32], k: f32) {
        d.iter_mut().for_each(|d| *d *= k);
    }
}

/// Los vecinos de la muestra `i` de un grupo en el otro, de `n`; en los bordes se refleja.
#[inline]
fn vecinos(i: usize, k: usize, n: usize) -> (usize, usize) {
    let a = (i + k).checked_sub(1).filter(|&a| a < n);
    let b = (i + k < n).then_some(i + k);
    (a.or(b).unwrap_or(0), b.or(a).unwrap_or(0))
}

/// Columnas que se tratan a la vez en vertical, para no salir de la caché L1.
const COLUMNAS: usize = 32;

/// Deshace un nivel: el plano trae juntas las bajas y las altas, y queda con las muestras en su sitio.
fn sintesis<T: Muestra + Send + Sync>(v: &mut [T], ancho: usize, n: &Nivel, tmp: &mut Vec<T>, repartir: Option<&Repartir>) {
    let (w, h) = ((n.x1 - n.x0) as usize, (n.y1 - n.y0) as usize);
    if w == 0 || h == 0 {
        return;
    }
    let (ix, iy) = ((n.x0 & 1) as usize, (n.y0 & 1) as usize);
    let bajas = (w + 1 - ix) / 2;
    let horiz_fila = |f: &mut [T], tmp: &mut [T]| {
        let f = &mut f[..w];
        if w == 1 {
            if ix == 1 {
                f[0] = f[0].mitad();
            }
            return;
        }
        let (l, a) = f.split_at_mut(bajas);
        if let Some((kl, ka)) = T::ESCALA {
            T::escalar(l, kl);
            T::escalar(a, ka);
        }
        for &(altas, k) in T::PASOS {
            let (d, o, s) = if altas { (&mut *a, &*l, 1 - ix) } else { (&mut *l, &*a, ix) };
            let (nd, no) = (d.len(), o.len());
            // El primero y el último, con el borde; en medio, de un tirón.
            let ini = (1 - s).min(nd);
            let fin = no.saturating_sub(s).min(nd).max(ini);
            for i in (0..ini).chain(fin..nd) {
                let (x, y) = vecinos(i, s, no);
                T::elevar(&mut d[i..i + 1], &o[x..x + 1], &o[y..y + 1], k);
            }
            if fin > ini {
                let (x, m) = (ini + s - 1, fin - ini);
                T::elevar(&mut d[ini..fin], &o[x..x + m], &o[x + 1..x + 1 + m], k);
            }
        }
        for (i, &x) in l.iter().enumerate() {
            tmp[2 * i + ix] = x;
        }
        for (i, &x) in a.iter().enumerate() {
            tmp[2 * i + 1 - ix] = x;
        }
        f.copy_from_slice(&tmp[..w]);
    };
    let paralelo = repartir.filter(|_| w.saturating_mul(h) >= 256 * 1024 && h >= 64);
    if let Some(rep) = paralelo {
        let filas_banda = h.div_ceil(32).max(16);
        let bandas: Vec<Mutex<&mut [T]>> = v[..h * ancho].chunks_mut(filas_banda * ancho).map(Mutex::new).collect();
        rep(bandas.len(), &|k| {
            let Ok(mut trozo) = bandas[k].lock() else { return };
            let mut local = vec![T::default(); w];
            for f in trozo.chunks_mut(ancho) {
                horiz_fila(f, &mut local);
            }
        });
    } else {
        if tmp.len() < w {
            tmp.resize(w, T::default());
        }
        for f in v.chunks_mut(ancho).take(h) {
            horiz_fila(f, tmp);
        }
    }
    if h == 1 {
        if iy == 1 {
            v[..w].iter_mut().for_each(|x| *x = x.mitad());
        }
        return;
    }
    let bajas = (h + 1 - iy) / 2;
    let vert_franja = |t: &mut [T], c: usize| {
        if let Some((kl, ka)) = T::ESCALA {
            for (y, f) in t.chunks_exact_mut(c).enumerate() {
                T::escalar(f, if y & 1 == iy { kl } else { ka });
            }
        }
        for &(altas, k) in T::PASOS {
            for y in ((altas as usize ^ iy)..h).step_by(2) {
                let (antes, r) = t.split_at_mut(y * c);
                let (d, despues) = r.split_at_mut(c);
                let a = y.checked_sub(1).map(|y| &antes[y * c..][..c]);
                let b = (y + 1 < h).then(|| &despues[..c]);
                if let (Some(a), Some(b)) = (a.or(b), b.or(a)) {
                    T::elevar(d, a, b, k);
                }
            }
        }
    };
    if let Some(rep) = paralelo {
        let franjas = w.div_ceil(COLUMNAS);
        let resultados: Vec<Mutex<Vec<T>>> = (0..franjas).map(|_| Mutex::new(Vec::new())).collect();
        let v_ref: &[T] = &*v;
        rep(franjas, &|idx| {
            let x0 = idx * COLUMNAS;
            let c = COLUMNAS.min(w - x0);
            let mut t = vec![T::default(); h * c];
            for y in 0..h {
                let d = if y < bajas { 2 * y + iy } else { 2 * (y - bajas) + 1 - iy };
                t[d * c..][..c].copy_from_slice(&v_ref[y * ancho + x0..][..c]);
            }
            vert_franja(&mut t, c);
            if let Ok(mut s) = resultados[idx].lock() {
                *s = t;
            }
        });
        for (idx, m) in resultados.into_iter().enumerate() {
            let Ok(t) = m.into_inner() else { continue };
            let x0 = idx * COLUMNAS;
            let c = COLUMNAS.min(w - x0);
            for y in 0..h {
                v[y * ancho + x0..][..c].copy_from_slice(&t[y * c..][..c]);
            }
        }
        return;
    }
    let necesario = h * w.min(COLUMNAS);
    if tmp.len() < necesario {
        tmp.resize(necesario, T::default());
    }
    for x0 in (0..w).step_by(COLUMNAS) {
        let c = COLUMNAS.min(w - x0);
        // Cada fila a su sitio definitivo.
        for y in 0..h {
            let d = if y < bajas { 2 * y + iy } else { 2 * (y - bajas) + 1 - iy };
            tmp[d * c..][..c].copy_from_slice(&v[y * ancho + x0..][..c]);
        }
        let t = &mut tmp[..h * c];
        vert_franja(t, c);
        for y in 0..h {
            v[y * ancho + x0..][..c].copy_from_slice(&t[y * c..][..c]);
        }
    }
}

/// Un componente de una tesela, reconstruido con los niveles que se dan.
/// Devuelve `None` si ningún bloque tiene pasadas (el plano es entero cero).
fn plano<T: Muestra + Send + Sync>(
    niveles: &[Nivel],
    e: &Estilo,
    roi: u32,
    d: &[u8],
    tr: &mut Trabajo,
    tmp: &mut Vec<T>,
    repartir: Option<&Repartir>,
) -> Option<Vec<T>> {
    let (w, h) = niveles.last().map_or((0, 0), |n| ((n.x1 - n.x0) as usize, (n.y1 - n.y0) as usize));
    if w == 0 || h == 0 {
        return None;
    }
    let alguno = niveles
        .iter()
        .any(|n| n.bandas.iter().any(|b| b.precintos.iter().any(|q| q.bloques.iter().any(|c| c.pasadas > 0))));
    if !alguno {
        return None;
    }
    let mut v = vec![T::default(); w * h];
    let mut hay_datos = false;
    for (r, n) in niveles.iter().enumerate() {
        if let Some(rep) = repartir {
            let lista: Vec<(&Banda, &Bloque)> = n
                .bandas
                .iter()
                .flat_map(|b| b.precintos.iter().flat_map(move |q| q.bloques.iter().filter(|c| c.pasadas > 0).map(move |c| (b, c))))
                .collect();
            let trabajo_cb: usize = lista
                .iter()
                .map(|(_, c)| (c.x1 - c.x0) as usize * (c.y1 - c.y0) as usize * c.pasadas as usize)
                .sum();
            if lista.len() >= 4 && trabajo_cb >= 256 * 1024 {
                hay_datos = true;
                let bolsa: Mutex<Vec<Trabajo>> = Mutex::new(Vec::new());
                let salidas: Vec<Mutex<Vec<u32>>> = (0..lista.len()).map(|_| Mutex::new(Vec::new())).collect();
                rep(lista.len(), &|k| {
                    let (b, c) = lista[k];
                    let mut t = bolsa.lock().ok().and_then(|mut g| g.pop()).unwrap_or_default();
                    t.bloque(c, b, e.modo, d);
                    let res = std::mem::take(&mut t.v);
                    if let Ok(mut s) = salidas[k].lock() {
                        *s = res;
                    }
                    if let Ok(mut g) = bolsa.lock() {
                        g.push(t);
                    }
                });
                for (k, (b, c)) in lista.into_iter().enumerate() {
                    let Ok(mut res) = salidas[k].lock() else { continue };
                    let bw = (c.x1 - c.x0) as usize;
                    let x = b.ox + (c.x0 - b.x0) as usize;
                    let y = b.oy + (c.y0 - b.y0) as usize;
                    for (j, f) in res.chunks_exact(bw).enumerate() {
                        for (s, &q) in v[(y + j) * w + x..][..bw].iter_mut().zip(f) {
                            let mut m = q & 0x7fff_ffff;
                            if roi > 0 && m as u64 >= 2u64 << roi {
                                m >>= roi;
                            }
                            *s = T::de(m, q >> 31 != 0, b.paso);
                        }
                    }
                    res.clear();
                }
                if r > 0 {
                    sintesis(&mut v, w, n, tmp, repartir);
                }
                continue;
            }
        }
        for b in &n.bandas {
            for c in b.precintos.iter().flat_map(|q| &q.bloques).filter(|c| c.pasadas > 0) {
                hay_datos = true;
                tr.bloque(c, b, e.modo, d);
                let x = b.ox + (c.x0 - b.x0) as usize;
                let y = b.oy + (c.y0 - b.y0) as usize;
                for (j, f) in tr.v.chunks_exact(tr.w).enumerate() {
                    for (s, &q) in v[(y + j) * w + x..][..tr.w].iter_mut().zip(f) {
                        let mut m = q & 0x7fff_ffff;
                        if roi > 0 && m as u64 >= 2u64 << roi {
                            m >>= roi;
                        }
                        *s = T::de(m, q >> 31 != 0, b.paso);
                    }
                }
            }
        }
        if r > 0 && hay_datos {
            sintesis(&mut v, w, n, tmp, repartir);
        }
    }
    Some(v)
}

enum Plano {
    Cero(usize),
    Entero(Vec<i32>),
    Real(Vec<f32>),
}

// --- La imagen ---

#[derive(Default)]
struct Tesela<'a> {
    ajustes: Ajustes,
    empezada: bool,
    datos: Vec<&'a [u8]>,
    cabeceras: Vec<u8>,
    aparte: bool,
}

enum Planos {
    U8(Vec<Vec<u8>>),
    U16(Vec<Vec<u16>>),
}

struct Imagen {
    t: Tamano,
    /// Niveles de resolución que se dejan sin decodificar.
    red: u32,
    /// Muestras de cada componente, sin signo (u8 si todos los componentes caben en 8 bits).
    planos: Planos,
}

enum DatosTesela {
    Constante(u16),
    U8(Vec<u8>),
    U16(Vec<u16>),
}

struct SalidaTesela {
    comp: usize,
    x0: usize,
    y0: usize,
    ancho: usize,
    alto: usize,
    datos: DatosTesela,
}

fn lado_de(t: &Tamano, red: u32, c: usize) -> (u32, u32, usize, usize) {
    let c = &t.comps[c];
    let l = |v: u32, d: u32| techo(v.div_ceil(d), red);
    let (x0, y0) = (l(t.x0, c.dx), l(t.y0, c.dy));
    (x0, y0, (l(t.x1, c.dx) - x0) as usize, (l(t.y1, c.dy) - y0) as usize)
}

fn decodificar_tesela(
    t: &Tamano,
    red: u32,
    (i, j): (u32, u32),
    te: &Tesela,
    tr: &mut Trabajo,
    rep_bloques: Option<&Repartir>,
    en_u8: bool,
) -> R<Vec<SalidaTesela>> {
    let corte = |o: u32, l: u32, i: u32, a: u32, b: u32| {
        let ini = o as u64 + l as u64 * i as u64;
        (ini.clamp(a as u64, b as u64) as u32, (ini + l as u64).clamp(a as u64, b as u64) as u32)
    };
    let (x0, x1) = corte(t.tx0, t.tw, i, t.x0, t.x1);
    let (y0, y1) = corte(t.ty0, t.th, j, t.y0, t.y1);
    let caja = [x0, y0, x1, y1];
    let a = &te.ajustes;
    let mut piezas = 0;
    let mut ps = Vec::new();
    for (c, k) in t.comps.iter().enumerate() {
        if a.estilos[c].0.precintos.is_empty() {
            return error("no dice cómo está codificada");
        }
        ps.push(Pieza::new(caja, k, &a.estilos[c].0, &a.cuantos[c].0, a.roi[c], &mut piezas)?);
    }
    let unido;
    let datos: &[u8] = if te.datos.len() == 1 {
        te.datos[0]
    } else {
        unido = te.datos.concat();
        &unido
    };
    paquetes(&mut ps, t, a, datos, te.aparte.then_some(&te.cabeceras), caja, red);
    let mut v: Vec<Plano> = Vec::with_capacity(ps.len());
    for (c, p) in ps.iter().enumerate() {
        let e = &a.estilos[c].0;
        // Con menos niveles que los demás se queda en lo mínimo, y el hueco sin pintar.
        let n = &p.niveles[..p.niveles.len().saturating_sub(red as usize)];
        let muestras = n.last().map_or(0, |n| (n.x1 - n.x0) as usize * (n.y1 - n.y0) as usize);
        if e.reversible {
            let mut tmp = std::mem::take(&mut tr.tmp_i32);
            let res = plano(n, e, a.roi[c], datos, tr, &mut tmp, rep_bloques);
            tr.tmp_i32 = tmp;
            v.push(match res {
                Some(b) => Plano::Entero(b),
                None => Plano::Cero(muestras),
            });
        } else {
            let mut tmp = std::mem::take(&mut tr.tmp_f32);
            let res = plano(n, e, a.roi[c], datos, tr, &mut tmp, rep_bloques);
            tr.tmp_f32 = tmp;
            v.push(match res {
                Some(b) => Plano::Real(b),
                None => Plano::Cero(muestras),
            });
        }
    }
    if a.mezcla
        && let [x, y, z, ..] = &mut v[..]
        && !matches!((&*x, &*y, &*z), (Plano::Cero(_), Plano::Cero(_), Plano::Cero(_)))
    {
        let rev = a.estilos[0].0.reversible;
        for p in [&mut *x, &mut *y, &mut *z] {
            if let Plano::Cero(m) = *p {
                *p = if rev { Plano::Entero(vec![0; m]) } else { Plano::Real(vec![0.0; m]) };
            }
        }
        desmezclar(x, y, z, rep_bloques);
    }
    let mut salidas = Vec::with_capacity(ps.len());
    for (c, (p, v)) in ps.iter().zip(v).enumerate() {
        let (cx, cy, _, _) = lado_de(t, red, c);
        let k = t.comps[c];
        // Los de más de 16 bits se quedan con los altos.
        let baja = k.bits.saturating_sub(16);
        let (max, medio) = ((1i64 << k.bits) - 1, 1i64 << (k.bits - 1));
        let Some(p) = p.niveles.len().checked_sub(1 + red as usize).map(|idx| &p.niveles[idx]) else { continue };
        let ancho = (p.x1 - p.x0) as usize;
        let alto = if ancho == 0 { 0 } else { (p.y1 - p.y0) as usize };
        if alto == 0 {
            continue;
        }
        let datos = match &v {
            Plano::Cero(_) => DatosTesela::Constante((medio.clamp(0, max) >> baja) as u16),
            Plano::Entero(v) if en_u8 => {
                let (medio, max) = (medio as i32, max as i32);
                let mut out = vec![0u8; ancho * alto];
                out.iter_mut()
                    .zip(v)
                    .for_each(|(d, &v)| *d = (v.saturating_add(medio).clamp(0, max)) as u8);
                DatosTesela::U8(out)
            }
            Plano::Real(v) if en_u8 => {
                let (medio, max) = (medio as f32 + 0.5, max as f32);
                let mut out = vec![0u8; ancho * alto];
                out.iter_mut()
                    .zip(v)
                    .for_each(|(d, &v)| *d = (v + medio).clamp(0.0, max) as u8);
                DatosTesela::U8(out)
            }
            Plano::Entero(v) => {
                let mut out = vec![0u16; ancho * alto];
                out.iter_mut()
                    .zip(v)
                    .for_each(|(d, &v)| *d = ((v as i64 + medio).clamp(0, max) >> baja) as u16);
                DatosTesela::U16(out)
            }
            Plano::Real(v) => {
                let (medio, max) = (medio as f32 + 0.5, max as f32);
                let mut out = vec![0u16; ancho * alto];
                out.iter_mut()
                    .zip(v)
                    .for_each(|(d, &v)| *d = ((v + medio).clamp(0.0, max) as i64 >> baja) as u16);
                DatosTesela::U16(out)
            }
        };
        salidas.push(SalidaTesela {
            comp: c,
            x0: (p.x0 - cx) as usize,
            y0: (p.y0 - cy) as usize,
            ancho,
            alto,
            datos,
        });
    }
    Ok(salidas)
}

impl Imagen {
    /// Comienzo y tamaño del plano de un componente.
    fn lado(&self, c: usize) -> (u32, u32, usize, usize) {
        lado_de(&self.t, self.red, c)
    }

    fn volcar(&mut self, bloques: Vec<SalidaTesela>) {
        for s in bloques {
            let (_, _, w, _) = self.lado(s.comp);
            match (&mut self.planos, s.datos) {
                (Planos::U8(planos), DatosTesela::Constante(val)) => {
                    let plano = &mut planos[s.comp];
                    let v = val as u8;
                    if s.x0 == 0 && s.ancho == w {
                        plano[s.y0 * w..(s.y0 + s.alto) * w].fill(v);
                    } else {
                        for y in 0..s.alto {
                            plano[(s.y0 + y) * w + s.x0..][..s.ancho].fill(v);
                        }
                    }
                }
                (Planos::U8(planos), DatosTesela::U8(datos)) => {
                    let plano = &mut planos[s.comp];
                    if s.x0 == 0 && s.ancho == w {
                        plano[s.y0 * w..(s.y0 + s.alto) * w].copy_from_slice(&datos);
                    } else {
                        for y in 0..s.alto {
                            plano[(s.y0 + y) * w + s.x0..][..s.ancho].copy_from_slice(&datos[y * s.ancho..][..s.ancho]);
                        }
                    }
                }
                (Planos::U16(planos), DatosTesela::Constante(val)) => {
                    let plano = &mut planos[s.comp];
                    for y in 0..s.alto {
                        plano[(s.y0 + y) * w + s.x0..][..s.ancho].fill(val);
                    }
                }
                (Planos::U16(planos), DatosTesela::U16(datos)) => {
                    let plano = &mut planos[s.comp];
                    for y in 0..s.alto {
                        plano[(s.y0 + y) * w + s.x0..][..s.ancho].copy_from_slice(&datos[y * s.ancho..][..s.ancho]);
                    }
                }
                _ => {}
            }
        }
    }

    fn leer(d: &[u8], red: u32, repartir: Option<&Repartir>) -> R<Imagen> {
        let mut l = Lee(d);
        let (t, generales, ppm) = principal(&mut l)?;
        let (w, h) = t.lados(red);
        if w as u64 * h as u64 * t.comps.len() as u64 > TOPE_MUESTRAS {
            return error("imagen demasiado grande");
        }
        let nx = (t.x1 - t.tx0).div_ceil(t.tw) as usize;
        let ny = (t.y1 - t.ty0).div_ceil(t.th) as usize;
        if nx.saturating_mul(ny) > 65535 {
            return error("demasiadas teselas");
        }
        let mut teselas: Vec<Tesela> = Vec::new();
        teselas.resize_with(nx * ny, Tesela::default);
        let mut lppm = Lee(&ppm);
        // Partes de tesela: la primera ya ha perdido su marcador. Lo que falte por estar cortado, falta.
        while let Ok(s) = l.tomar(10) {
            let mut c = Lee(&s[2..]);
            let (i, largo) = (c.u16()? as usize, c.u32()? as usize);
            // El largo cuenta desde el marcador.
            let resto = if largo == 0 { l.0.len() } else { largo.saturating_sub(12).min(l.0.len()) };
            let mut parte = Lee(l.tomar(resto)?);
            if let Some(te) = teselas.get_mut(i) {
                if !te.empezada {
                    te.ajustes = generales.para_tesela();
                    te.empezada = true;
                }
                let mut primero = te.datos.is_empty();
                while let Ok(m) = parte.u16() {
                    if m == 0xff93 {
                        te.datos.push(parte.0);
                        break;
                    }
                    let Ok(n) = parte.u16() else { break };
                    let Ok(s) = parte.tomar((n as usize).saturating_sub(2)) else { break };
                    if m == 0xff61 {
                        te.cabeceras.extend_from_slice(s.get(1..).unwrap_or(&[]));
                        te.aparte = true;
                    } else {
                        te.ajustes.marcador(m as u8, s, &mut primero)?;
                    }
                }
                if !lppm.0.is_empty()
                    && let Ok(n) = lppm.u32()
                {
                    te.cabeceras.extend_from_slice(lppm.tomar((n as usize).min(lppm.0.len()))?);
                    te.aparte = true;
                }
            }
            if !matches!(l.u16(), Ok(0xff90)) {
                break;
            }
        }
        let en_u8 = t.comps.iter().all(|c| c.bits <= 8);
        let planos = if en_u8 {
            let mut v = Vec::with_capacity(t.comps.len());
            for c in 0..t.comps.len() {
                let (_, _, cw, ch) = lado_de(&t, red, c);
                v.push(vec![0u8; cw * ch]);
            }
            Planos::U8(v)
        } else {
            let mut v = Vec::with_capacity(t.comps.len());
            for c in 0..t.comps.len() {
                let (_, _, cw, ch) = lado_de(&t, red, c);
                v.push(vec![0u16; cw * ch]);
            }
            Planos::U16(v)
        };
        let mut im = Imagen { t, red, planos };
        let activas: Vec<(u32, u32, Tesela)> = teselas
            .into_iter()
            .enumerate()
            .filter(|t| !t.1.datos.is_empty())
            .map(|(i, te)| ((i % nx) as u32, (i / nx) as u32, te))
            .collect();
        let muestras_totales = w.saturating_mul(h).saturating_mul(im.t.comps.len());
        if activas.len() >= 2
            && muestras_totales >= 128 * 1024
            && let Some(rep) = repartir
        {
            let bolsa: Mutex<Vec<Trabajo>> = Mutex::new(Vec::new());
            let resultados: Vec<Mutex<Option<R<Vec<SalidaTesela>>>>> = (0..activas.len()).map(|_| Mutex::new(None)).collect();
            let t_ref = &im.t;
            rep(activas.len(), &|k| {
                let (i, j, ref te) = activas[k];
                let mut tr = bolsa.lock().ok().and_then(|mut g| g.pop()).unwrap_or_default();
                let res = decodificar_tesela(t_ref, red, (i, j), te, &mut tr, None, en_u8);
                if let Ok(mut s) = resultados[k].lock() {
                    *s = Some(res);
                }
                if let Ok(mut g) = bolsa.lock() {
                    g.push(tr);
                }
            });
            for r in resultados {
                let Some(res) = r.into_inner().ok().flatten() else {
                    return error("tesela sin decodificar");
                };
                im.volcar(res?);
            }
        } else {
            let mut tr = Trabajo::default();
            for (i, j, te) in &activas {
                let bloques = decodificar_tesela(&im.t, red, (*i, *j), te, &mut tr, repartir, en_u8)?;
                im.volcar(bloques);
            }
        }
        Ok(im)
    }

    /// Los canales pedidos, a 8 bits y entrelazados.
    fn entrelazar(mut self, canales: &[Canal], e: &Envoltorio, repartir: Option<&Repartir>) -> Vec<u8> {
        let ((w, h), n) = (self.t.lados(self.red), canales.len());
        if w == 0 || h == 0 || n == 0 {
            return vec![0u8; w * h * n];
        }
        // Ruta directa sin copia ni tabla para planos u8 de 8 bits, 1:1 y sin paleta.
        if let Planos::U8(ref mut planos) = self.planos
            && canales.iter().all(|&(c, col)| {
                let k = self.t.comps[c];
                let (cx, cy, cw, ch) = lado_de(&self.t, self.red, c);
                col.is_none()
                    && k.bits == 8
                    && k.dx == 1
                    && k.dy == 1
                    && cx == techo(self.t.x0, self.red)
                    && cy == techo(self.t.y0, self.red)
                    && cw == w
                    && ch == h
            })
        {
            if let &[(c, None)] = canales {
                return std::mem::take(&mut planos[c]);
            }
            if let &[(c0, None), (c1, None), (c2, None)] = canales {
                let (p0, p1, p2) = (&planos[c0], &planos[c1], &planos[c2]);
                let mut sal = vec![0u8; w * h * 3];
                for (((dst, &r), &g), &b) in sal.as_chunks_mut::<3>().0.iter_mut().zip(p0).zip(p1).zip(p2) {
                    *dst = [r, g, b];
                }
                return sal;
            }
        }
        let (x0, y0) = (techo(self.t.x0, self.red), techo(self.t.y0, self.red));
        let mut sal = vec![0u8; w * h * n];
        struct CanalTabla {
            c: usize,
            cx: u32,
            cy: u32,
            cw: usize,
            ch: usize,
            dx: u32,
            dy: u32,
            tabla: Vec<u8>,
        }
        let tablas: Vec<Option<CanalTabla>> = canales
            .iter()
            .map(|&(c, columna)| {
                let k = self.t.comps[c];
                let (cx, cy, cw, ch) = self.lado(c);
                if cw == 0 || ch == 0 {
                    return None;
                }
                let bits = k.bits.min(16);
                let columna = columna.and_then(|j| e.paleta.get(j)).filter(|c| !c.is_empty());
                let tabla: Vec<u8> = (0..1u32 << bits)
                    .map(|v| match columna {
                        Some(c) => c[(v as usize).min(c.len() - 1)],
                        None => a_8(v, bits),
                    })
                    .collect();
                Some(CanalTabla { c, cx, cy, cw, ch, dx: k.dx, dy: k.dy, tabla })
            })
            .collect();
        let llenar = |y_ini: usize, y_fin: usize, dst: &mut [u8]| {
            for (i, info) in tablas.iter().enumerate() {
                let Some(t) = info else { continue };
                match &self.planos {
                    Planos::U8(planos) => {
                        let plano = &planos[t.c];
                        for y in y_ini..y_fin {
                            let fy = ((y0 + y as u32) / t.dy).saturating_sub(t.cy) as usize;
                            let f = &plano[fy.min(t.ch - 1) * t.cw..][..t.cw];
                            let d = dst[(y - y_ini) * w * n..][..w * n].iter_mut().skip(i).step_by(n);
                            if t.dx == 1 {
                                d.zip(f).for_each(|(d, &v)| *d = t.tabla[v as usize]);
                            } else {
                                for (x, d) in d.enumerate() {
                                    let fx = ((x0 + x as u32) / t.dx).saturating_sub(t.cx) as usize;
                                    *d = t.tabla[f[fx.min(t.cw - 1)] as usize];
                                }
                            }
                        }
                    }
                    Planos::U16(planos) => {
                        let plano = &planos[t.c];
                        for y in y_ini..y_fin {
                            let fy = ((y0 + y as u32) / t.dy).saturating_sub(t.cy) as usize;
                            let f = &plano[fy.min(t.ch - 1) * t.cw..][..t.cw];
                            let d = dst[(y - y_ini) * w * n..][..w * n].iter_mut().skip(i).step_by(n);
                            if t.dx == 1 {
                                d.zip(f).for_each(|(d, &v)| *d = t.tabla[v as usize]);
                            } else {
                                for (x, d) in d.enumerate() {
                                    let fx = ((x0 + x as u32) / t.dx).saturating_sub(t.cx) as usize;
                                    *d = t.tabla[f[fx.min(t.cw - 1)] as usize];
                                }
                            }
                        }
                    }
                }
            }
        };
        if let Some(rep) = repartir
            && w.saturating_mul(h) >= 256 * 1024
            && h >= 64
        {
            let filas_banda = h.div_ceil(32).max(16);
            let mut bandas: Vec<(usize, usize, Mutex<&mut [u8]>)> = Vec::new();
            let mut resto = sal.as_mut_slice();
            let mut y = 0;
            while y < h {
                let y1 = (y + filas_banda).min(h);
                let (trozo, sig) = resto.split_at_mut((y1 - y) * w * n);
                bandas.push((y, y1, Mutex::new(trozo)));
                resto = sig;
                y = y1;
            }
            rep(bandas.len(), &|k| {
                let (y0, y1, ref m) = bandas[k];
                if let Ok(mut dst) = m.lock() {
                    llenar(y0, y1, &mut dst);
                }
            });
            return sal;
        }
        llenar(0, h, &mut sal);
        sal
    }
}

/// Deshace la mezcla de los tres primeros componentes (anexo G).
fn desmezclar(x: &mut Plano, y: &mut Plano, z: &mut Plano, repartir: Option<&Repartir>) {
    type Tri<'a, T> = (&'a mut [T], &'a mut [T], &'a mut [T]);
    match (x, y, z) {
        (Plano::Entero(x), Plano::Entero(y), Plano::Entero(z)) => {
            let n = x.len().min(y.len()).min(z.len());
            if let Some(rep) = repartir
                && n >= 256 * 1024
            {
                let paso = n.div_ceil(32).max(16 * 1024);
                let lotes: Vec<Mutex<Tri<i32>>> = x[..n]
                    .chunks_mut(paso)
                    .zip(y[..n].chunks_mut(paso))
                    .zip(z[..n].chunks_mut(paso))
                    .map(|((a, b), c)| Mutex::new((a, b, c)))
                    .collect();
                rep(lotes.len(), &|k| {
                    let Ok(mut g) = lotes[k].lock() else { return };
                    let (a, b, c) = &mut *g;
                    for ((x, y), z) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        let gv = x.wrapping_sub(y.wrapping_add(*z) >> 2);
                        (*x, *y, *z) = (z.wrapping_add(gv), gv, y.wrapping_add(gv));
                    }
                });
                return;
            }
            for ((x, y), z) in x.iter_mut().zip(y).zip(z) {
                let g = x.wrapping_sub(y.wrapping_add(*z) >> 2);
                (*x, *y, *z) = (z.wrapping_add(g), g, y.wrapping_add(g));
            }
        }
        (Plano::Real(x), Plano::Real(y), Plano::Real(z)) => {
            let n = x.len().min(y.len()).min(z.len());
            if let Some(rep) = repartir
                && n >= 256 * 1024
            {
                let paso = n.div_ceil(32).max(16 * 1024);
                let lotes: Vec<Mutex<Tri<f32>>> = x[..n]
                    .chunks_mut(paso)
                    .zip(y[..n].chunks_mut(paso))
                    .zip(z[..n].chunks_mut(paso))
                    .map(|((a, b), c)| Mutex::new((a, b, c)))
                    .collect();
                rep(lotes.len(), &|k| {
                    let Ok(mut g) = lotes[k].lock() else { return };
                    let (a, b, c) = &mut *g;
                    for ((x, y), z) in a.iter_mut().zip(b.iter_mut()).zip(c.iter_mut()) {
                        (*x, *y, *z) = a_rgb(*x, *y, *z);
                    }
                });
                return;
            }
            for ((x, y), z) in x.iter_mut().zip(y).zip(z) {
                (*x, *y, *z) = a_rgb(*x, *y, *z);
            }
        }
        _ => {}
    }
}

fn a_rgb(l: f32, b: f32, r: f32) -> (f32, f32, f32) {
    (l + 1.402 * r, l - 0.344_136 * b - 0.714_136 * r, l + 1.772 * b)
}

fn decodificar(d: &[u8], q: ParametrosJpx, repartir: Option<&Repartir>) -> R<Vec<u8>> {
    let (e, c) = abrir(d)?;
    let im = Imagen::leer(c, q.reduccion, repartir)?;
    let (color, alfa) = e.reparto(im.t.comps.len(), q.colores);
    if q.opacidad {
        return Ok(match alfa {
            Some(a) => im.entrelazar(&[a], &e, repartir),
            None => {
                let (w, h) = im.t.lados(q.reduccion);
                vec![255; w * h]
            }
        });
    }
    if q.indices {
        return Ok(match im.planos {
            Planos::U8(mut p) => std::mem::take(&mut p[0]),
            Planos::U16(p) => p[0].iter().map(|&v| v.min(255) as u8).collect(),
        });
    }
    let mut sal = im.entrelazar(&color, &e, repartir);
    if e.espacio == 18 && color.len() == 3 {
        // sYCC
        for p in sal.as_chunks_mut::<3>().0 {
            let (r, g, b) = a_rgb(p[0] as f32, p[1] as f32 - 128.0, p[2] as f32 - 128.0);
            *p = [r, g, b].map(|v| (v + 0.5) as u8);
        }
    }
    Ok(sal)
}

/// Qué se quiere de la imagen.
#[derive(Clone, Copy, Debug, Default)]
pub struct ParametrosJpx {
    /// El canal de opacidad en vez de los de color.
    pub opacidad: bool,
    /// El primer componente tal cual, sin pasar por la paleta ni llevarlo a 8 bits.
    pub indices: bool,
    /// Canales de color que se esperan; cero, los que diga la imagen.
    pub colores: usize,
    /// Veces que se deja en la mitad.
    pub reduccion: u32,
}

pub struct Jpx<O: Origen> {
    origen: Option<O>,
    p: ParametrosJpx,
    repartir: Option<Repartir>,
    sal: Vec<u8>,
    pos: usize,
}

impl<O: Origen> Jpx<O> {
    pub fn new(origen: O, p: ParametrosJpx) -> Self {
        Self::con_reparto(origen, p, None)
    }

    pub fn con_reparto(origen: O, p: ParametrosJpx, repartir: Option<Repartir>) -> Self {
        Jpx { origen: Some(origen), p, repartir, sal: vec![], pos: 0 }
    }
}

impl<O: Origen> Origen for Jpx<O> {
    fn leer(&mut self, buf: &mut [u8]) -> R<usize> {
        if let Some(mut o) = self.origen.take() {
            self.sal = decodificar(&leer_todo(&mut o, TOPE_DATOS)?, self.p, self.repartir.as_ref())?;
        }
        let r = &self.sal[self.pos..];
        let n = r.len().min(buf.len());
        buf[..n].copy_from_slice(&r[..n]);
        self.pos += n;
        Ok(n)
    }
}
