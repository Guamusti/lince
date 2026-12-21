//! Bucle del intérprete sobre los content streams, leídos en streaming.

use std::collections::BTreeSet;
use std::sync::Arc;

use filtros::{ErrorFiltro, Origen};
use raster::{
    Caja, Capa, Extra, Matriz, Mezcla, Op, Pluma, Punto, Regla, Remate, Reparto, Tinta, Trayecto, Union, trazar,
};
use sintaxis::{Documento, Flujo, Lector, Lexer, Objeto, Pagina, Parser, Resultado, Token};

use crate::estado::{Color, Espacio, Estado};
use crate::grabar::{Destino, grabar_recorte};

/// Profundidad máxima de `q` anidados; los que pasen se cuentan pero no guardan estado.
const TOPE_Q: usize = 1 << 16;
/// Operandos máximos acumulados antes de un operador (los de más se descartan).
const TOPE_OPERANDOS: usize = 1 << 16;
/// Subpaths que se trazan de una vez: un path con más se traza por trozos (si es opaco).
const SUBS_TRAZO: usize = 4096;

/// Lo que la página usa y el motor aún no dibuja. Ordenado, sin repetir.
pub type Avisos = BTreeSet<&'static str>;

/// Los content streams de la página, uno tras otro, separados por un blanco.
struct Contenidos<'a> {
    doc: &'a Documento,
    flujos: Vec<Flujo>,
    siguiente: usize,
    actual: Option<Box<dyn Origen + Send>>,
    roto: bool,
}

impl Origen for Contenidos<'_> {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        loop {
            if let Some(o) = self.actual.as_mut() {
                match o.leer(buf) {
                    Ok(0) => self.actual = None,
                    Ok(n) => return Ok(n),
                    Err(_) => {
                        // Un stream roto no tumba la página: se sigue con el siguiente.
                        self.roto = true;
                        self.actual = None;
                    }
                }
                if !buf.is_empty() && self.siguiente < self.flujos.len() {
                    buf[0] = b'\n';
                    return Ok(1);
                }
            }
            let Some(f) = self.flujos.get(self.siguiente) else { return Ok(0) };
            self.siguiente += 1;
            match self.doc.abrir_flujo(f) {
                Ok(o) => self.actual = Some(o),
                Err(_) => self.roto = true,
            }
        }
    }
}

fn flujos_de(doc: &Documento, contents: Option<&Objeto>) -> Resultado<Vec<Flujo>> {
    let Some(c) = contents else { return Ok(vec![]) };
    let v = doc.resolver(c)?;
    Ok(match &*v {
        Objeto::Flujo(f) => vec![f.clone()],
        Objeto::Array(a) => {
            let mut sal = Vec::with_capacity(a.len());
            for x in a {
                if let Objeto::Flujo(f) = &*doc.resolver(x)? {
                    sal.push(f.clone());
                }
            }
            sal
        }
        _ => vec![],
    })
}

/// Operandos de un operador: los números por un lado y lo demás por otro, cada uno en su orden.
#[derive(Default)]
pub struct Operandos {
    pub nums: Vec<f64>,
    pub objs: Vec<Objeto>,
}

impl Operandos {
    #[inline]
    fn limpiar(&mut self) {
        self.nums.clear();
        if !self.objs.is_empty() {
            self.objs.clear();
        }
    }

    fn poner(&mut self, o: Objeto) {
        if self.nums.len() + self.objs.len() >= TOPE_OPERANDOS {
            self.limpiar();
        }
        match o.como_numero() {
            Some(v) => self.nums.push(v),
            None => self.objs.push(o),
        }
    }

    /// Los últimos `K` números, o `None` si falta alguno o no es finito.
    #[inline]
    fn ultimos<const K: usize>(&self) -> Option<[f64; K]> {
        let r = *self.nums.last_chunk::<K>()?;
        r.iter().all(|v| v.is_finite()).then_some(r)
    }
}

pub struct Interprete<'a> {
    #[allow(dead_code)] // lo usan los recursos (fase 4)
    pub doc: &'a Documento,
    pub reparto: Reparto<'a>,
    pub destino: Destino,
    pub estado: Estado,
    /// Estados guardados, y si su `q` se ha grabado en la lista (solo hace falta si hay recortes).
    pila: Vec<(Estado, bool)>,
    grabado: bool,
    q_perdidos: usize,
    trayecto: Trayecto,
    /// Recorte pendiente de `W`: se aplica tras el siguiente operador de pintado.
    recorte: Option<Regla>,
    pub ops: Operandos,
    pub avisos: Avisos,
}

impl<'a> Interprete<'a> {
    pub fn new(doc: &'a Documento, reparto: Reparto<'a>, base: Matriz, ancho: usize, alto: usize) -> Self {
        let visible = Caja::new(0.0, 0.0, ancho as f64, alto as f64);
        Self {
            doc,
            reparto,
            destino: Destino::new((0, 0, ancho, alto)),
            estado: Estado::new(base, visible),
            pila: Vec::new(),
            grabado: false,
            q_perdidos: 0,
            trayecto: Trayecto::new(),
            recorte: None,
            ops: Operandos::default(),
            avisos: Avisos::new(),
        }
    }

    #[inline]
    fn num(&self) -> Option<f64> {
        self.ops.nums.last().copied().filter(|v| v.is_finite())
    }

    #[inline]
    fn punto(&self, x: f64, y: f64) -> Punto {
        self.estado.ctm.aplicar(Punto::new(x, y))
    }

    pub fn guardar(&mut self) {
        if self.pila.len() < TOPE_Q {
            self.pila.push((self.estado.clone(), self.grabado));
            self.grabado = false;
        } else {
            self.q_perdidos += 1;
        }
    }

    pub fn restaurar(&mut self) -> Resultado<()> {
        if self.q_perdidos > 0 {
            self.q_perdidos -= 1;
        } else if let Some((e, g)) = self.pila.pop() {
            self.estado = e;
            if self.grabado {
                self.destino.op(Op::Restaurar, self.reparto)?;
            }
            self.grabado = g;
        }
        Ok(())
    }

    /// Recorta con un path en píxeles.
    pub fn recortar(&mut self, t: &Trayecto, regla: Regla) -> Resultado<()> {
        if !self.grabado {
            self.destino.lista.ops.push(Op::Guardar);
            self.grabado = true;
        }
        grabar_recorte(&mut self.destino.lista, t, regla);
        self.estado.visible = self.estado.visible.cortar(&t.caja());
        if self.destino.lista.ops.len().is_multiple_of(256) {
            self.destino.revisar(self.reparto)?;
        }
        Ok(())
    }

    fn tinta(&self, trazo: bool) -> Tinta {
        let e = &self.estado;
        let (Color(rgb), alfa) = if trazo { (e.trazo, e.alfa_trazo) } else { (e.relleno, e.alfa_relleno) };
        let extra = (e.mezcla != Mezcla::Normal || e.mascara.is_some())
            .then(|| Arc::new(Extra { pintor: None, mezcla: e.mezcla, mascara: e.mascara.clone() }));
        Tinta { rgb, alfa, extra }
    }

    pub fn rellenar_path(&mut self, t: &Trayecto, regla: Regla) -> Resultado<()> {
        if !t.caja().toca(&self.estado.visible) {
            return Ok(());
        }
        let tinta = self.tinta(false);
        if let Some(g) = self.destino.lista.geo(t, regla) {
            self.destino.op(Op::Pintar(g, tinta), self.reparto)?;
        }
        Ok(())
    }

    /// Un trazo de longitud cero: con remate redondo es un disco, y si no, nada. Los de menos de un
    /// píxel se graban como discos, sin pasar por polígonos. `false` si va por el camino normal.
    fn punto_suelto(&mut self, c: Punto) -> Resultado<bool> {
        let e = &self.estado;
        let r = e.pluma.grosor.abs() * e.ctm.escala_max() * 0.5;
        if e.pluma.remate != Remate::Redondo || !e.visible.crecer(r).toca(&Caja::new(c.x, c.y, c.x, c.y)) {
            return Ok(true);
        }
        let normal = e.mascara.is_none() && e.mezcla == Mezcla::Normal;
        if !(r > 0.0 && r < 0.499 && e.ctm.es_semejanza() && normal && !self.destino.celda) {
            return Ok(false);
        }
        let l = &mut self.destino.lista;
        let n = l.discos.len() as u32;
        l.discos.push([c.x as f32, c.y as f32]);
        // Con la misma tinta que el anterior, va en la misma operación.
        if let Some(Op::Discos(_, f, r2, ti)) = l.ops.last_mut()
            && *f == n
            && *r2 == r as f32
            && ti.rgb == e.trazo.0
            && ti.alfa == e.alfa_trazo
        {
            *f += 1;
            if n.is_multiple_of(1 << 16) {
                self.destino.revisar(self.reparto)?;
            }
            return Ok(true);
        }
        let tinta = self.tinta(true);
        self.destino.op(Op::Discos(n, n + 1, r as f32, tinta), self.reparto)?;
        Ok(true)
    }

    pub fn trazar_path(&mut self, t: &Trayecto) -> Resultado<()> {
        if let [(0, 2, _)] = t.subs[..]
            && t.puntos[0] == t.puntos[1]
            && self.punto_suelto(t.puntos[0])?
        {
            return Ok(());
        }
        let e = &self.estado;
        let margen = e.pluma.grosor.abs() * e.ctm.escala_max() * e.pluma.limite_inglete.max(1.5) + 1.0;
        if !t.caja().crecer(margen).toca(&e.visible) {
            return Ok(());
        }
        let tinta = self.tinta(true);
        // Un path opaco con muchísimos subpaths se puede trazar por trozos: la unión es la misma.
        let paso = if tinta.alfa >= 1.0 && tinta.extra.is_none() { SUBS_TRAZO } else { usize::MAX };
        let mut i = 0;
        let mut poli = Trayecto::new();
        while i < t.subs.len() {
            let f = i.saturating_add(paso).min(t.subs.len());
            poli.vaciar();
            let k = trazar(t, i..f, &self.estado.ctm, &self.estado.pluma, &self.estado.visible, &mut poli);
            if k > 0.0
                && let Some(g) = self.destino.lista.geo(&poli, Regla::NoNulo)
            {
                let ti = Tinta { alfa: tinta.alfa * k as f32, ..tinta.clone() };
                self.destino.op(Op::Pintar(g, ti), self.reparto)?;
            }
            i = f;
        }
        Ok(())
    }

    /// Termina el path en curso: lo rellena, lo traza y aplica el recorte pendiente.
    fn pintar(&mut self, relleno: Option<Regla>, trazo: bool) -> Resultado<()> {
        self.trayecto.terminar();
        let mut t = std::mem::take(&mut self.trayecto);
        if let Some(r) = relleno {
            self.rellenar_path(&t, r)?;
        }
        if trazo {
            self.trazar_path(&t)?;
        }
        if let Some(r) = self.recorte.take()
            && !t.is_empty()
        {
            self.recortar(&t, r)?;
        }
        t.vaciar();
        self.trayecto = t;
        Ok(())
    }

    fn color(&mut self, espacio: Espacio, trazo: bool) {
        let k = espacio.componentes();
        let mut c = [0.0f64; 4];
        let n = &self.ops.nums;
        let n = &n[n.len().saturating_sub(k)..];
        c[..n.len()].copy_from_slice(n);
        let col = Color::desde(espacio, &c[..k]);
        if trazo {
            self.estado.espacio_trazo = espacio;
            self.estado.trazo = col;
        } else {
            self.estado.espacio_relleno = espacio;
            self.estado.relleno = col;
        }
    }

    fn espacio(&mut self, trazo: bool) {
        let e = match self.ops.objs.last().and_then(Objeto::como_nombre).map(|n| n.bytes()) {
            Some(b"DeviceGray" | b"G") => Espacio::Gris,
            Some(b"DeviceRGB" | b"RGB") => Espacio::Rgb,
            Some(b"DeviceCMYK" | b"CMYK") => Espacio::Cmyk,
            Some(b"Pattern") => {
                self.avisos.insert("patrones (fase 6)");
                Espacio::Gris
            }
            _ => {
                self.avisos.insert("espacios de color con nombre (fase 7)");
                Espacio::Gris
            }
        };
        // Cambiar de espacio pone su color inicial: negro en los de dispositivo.
        let inicial = if e == Espacio::Cmyk { Color::desde(e, &[0.0, 0.0, 0.0, 1.0]) } else { Color::NEGRO };
        if trazo {
            self.estado.espacio_trazo = e;
            self.estado.trazo = inicial;
        } else {
            self.estado.espacio_relleno = e;
            self.estado.relleno = inicial;
        }
    }

    fn pluma(&mut self, f: impl FnOnce(&mut Pluma)) {
        f(Arc::make_mut(&mut self.estado.pluma));
    }

    fn ejecutar(&mut self, op: &[u8]) -> Resultado<()> {
        match op {
            // Construcción de paths
            b"m" => {
                if let Some([x, y]) = self.ops.ultimos() {
                    let p = self.punto(x, y);
                    self.trayecto.mover(p);
                }
            }
            b"l" => {
                if let Some([x, y]) = self.ops.ultimos() {
                    let p = self.punto(x, y);
                    self.trayecto.linea(p);
                }
            }
            b"c" => {
                if let Some([x1, y1, x2, y2, x3, y3]) = self.ops.ultimos() {
                    let (p1, p2, p3) = (self.punto(x1, y1), self.punto(x2, y2), self.punto(x3, y3));
                    self.trayecto.curva(p1, p2, p3);
                }
            }
            b"v" => {
                if let Some([x2, y2, x3, y3]) = self.ops.ultimos() {
                    let (p2, p3) = (self.punto(x2, y2), self.punto(x3, y3));
                    let p1 = self.trayecto.actual().unwrap_or(p3);
                    self.trayecto.curva(p1, p2, p3);
                }
            }
            b"y" => {
                if let Some([x1, y1, x3, y3]) = self.ops.ultimos() {
                    let (p1, p3) = (self.punto(x1, y1), self.punto(x3, y3));
                    self.trayecto.curva(p1, p3, p3);
                }
            }
            b"h" => self.trayecto.cerrar(),
            b"re" => {
                if let Some([x, y, w, h]) = self.ops.ultimos() {
                    let p = [self.punto(x, y), self.punto(x + w, y), self.punto(x + w, y + h), self.punto(x, y + h)];
                    self.trayecto.mover(p[0]);
                    for q in &p[1..] {
                        self.trayecto.linea(*q);
                    }
                    self.trayecto.cerrar();
                }
            }
            // Pintado
            b"S" => self.pintar(None, true)?,
            b"f" | b"F" => self.pintar(Some(Regla::NoNulo), false)?,
            b"f*" => self.pintar(Some(Regla::ParImpar), false)?,
            b"n" => self.pintar(None, false)?,
            b"B" => self.pintar(Some(Regla::NoNulo), true)?,
            b"B*" => self.pintar(Some(Regla::ParImpar), true)?,
            b"s" | b"b" | b"b*" => {
                self.trayecto.cerrar();
                let r = match op {
                    b"s" => None,
                    b"b" => Some(Regla::NoNulo),
                    _ => Some(Regla::ParImpar),
                };
                self.pintar(r, true)?;
            }
            b"W" => self.recorte = Some(Regla::NoNulo),
            b"W*" => self.recorte = Some(Regla::ParImpar),
            // Estado gráfico
            b"q" => self.guardar(),
            b"Q" => self.restaurar()?,
            b"cm" => {
                if let Some([a, b, c, d, e, f]) = self.ops.ultimos() {
                    self.estado.ctm = self.estado.ctm.tras(&Matriz::new(a, b, c, d, e, f));
                }
            }
            b"w" => {
                if let Some(w) = self.num() {
                    self.pluma(|p| p.grosor = w);
                }
            }
            b"J" => {
                if let Some(v) = self.num() {
                    self.pluma(|p| {
                        p.remate = match v as i64 {
                            1 => Remate::Redondo,
                            2 => Remate::Cuadrado,
                            _ => Remate::Plano,
                        }
                    });
                }
            }
            b"j" => {
                if let Some(v) = self.num() {
                    self.pluma(|p| {
                        p.union = match v as i64 {
                            1 => Union::Redonda,
                            2 => Union::Bisel,
                            _ => Union::Inglete,
                        }
                    });
                }
            }
            b"M" => {
                if let Some(v) = self.num() {
                    self.pluma(|p| p.limite_inglete = v.max(1.0));
                }
            }
            b"d" => {
                if let (Some(Objeto::Array(a)), Some(f)) = (self.ops.objs.first(), self.num()) {
                    let g: Vec<f64> = a.iter().filter_map(Objeto::como_numero).filter(|v| v.is_finite()).collect();
                    self.pluma(|p| (p.guiones, p.fase) = (g, f));
                }
            }
            b"gs" => {
                self.avisos.insert("ExtGState (fase 5)");
            }
            // Color
            b"g" => self.color(Espacio::Gris, false),
            b"G" => self.color(Espacio::Gris, true),
            b"rg" => self.color(Espacio::Rgb, false),
            b"RG" => self.color(Espacio::Rgb, true),
            b"k" => self.color(Espacio::Cmyk, false),
            b"K" => self.color(Espacio::Cmyk, true),
            b"cs" => self.espacio(false),
            b"CS" => self.espacio(true),
            b"sc" | b"scn" => {
                if matches!(self.ops.objs.last(), Some(Objeto::Nombre(_))) {
                    self.avisos.insert("patrones (fase 6)");
                } else {
                    self.color(self.estado.espacio_relleno, false);
                }
            }
            b"SC" | b"SCN" => {
                if matches!(self.ops.objs.last(), Some(Objeto::Nombre(_))) {
                    self.avisos.insert("patrones (fase 6)");
                } else {
                    self.color(self.estado.espacio_trazo, true);
                }
            }
            // Lo que aún no se dibuja
            b"BT" | b"ET" | b"Tc" | b"Tw" | b"Tz" | b"TL" | b"Tf" | b"Tr" | b"Ts" | b"Td" | b"TD" | b"Tm" | b"T*"
            | b"Tj" | b"TJ" | b"'" | b"\"" | b"d0" | b"d1" => {
                self.avisos.insert("texto (fase 7)");
            }
            b"Do" => {
                self.avisos.insert("XObjects (fase 5)");
            }
            b"sh" => {
                self.avisos.insert("sombreados (fase 4)");
            }
            _ => {} // BX/EX, contenido marcado y operadores desconocidos: se ignoran
        }
        Ok(())
    }

    /// Ejecuta un content stream hasta el final o hasta el primer error de sintaxis.
    pub fn ejecutar_origen<O: Origen>(&mut self, origen: O) -> Resultado<O> {
        let mut p = Parser::new(Lexer::new(Lector::new(origen, 0)), false);
        loop {
            if !p.hay_vista() {
                let n = self.ventana(p.lexer.lector.ventana())?;
                p.lexer.lector.consumir(n);
            }
            let t = match p.token() {
                Ok(t) => t,
                Err(_) => {
                    self.avisos.insert("content stream ilegible: se dibuja hasta el error");
                    break;
                }
            };
            match t {
                Token::Fin => break,
                Token::Palabra(w) => match w.bytes() {
                    b"true" => self.ops.poner(Objeto::Bool(true)),
                    b"false" => self.ops.poner(Objeto::Bool(false)),
                    b"null" => self.ops.poner(Objeto::Nulo),
                    b"BI" => {
                        if saltar_imagen_en_linea(&mut p).is_err() {
                            break;
                        }
                        self.avisos.insert("imágenes en línea (fase 5)");
                        self.ops.limpiar();
                    }
                    op => {
                        if !w.es_larga() {
                            self.ejecutar(op)?;
                        }
                        self.ops.limpiar();
                    }
                },
                Token::AbreArray | Token::AbreDic => match p.objeto_desde(t) {
                    Ok(o) => self.ops.poner(o),
                    Err(_) => break,
                },
                Token::Entero(i) => self.ops.poner(Objeto::Entero(i)),
                Token::Real(r) => self.ops.poner(Objeto::Real(r)),
                Token::Cadena(s) => self.ops.poner(Objeto::Cadena(s)),
                Token::Nombre(n) => self.ops.poner(Objeto::Nombre(n)),
                Token::CierraArray | Token::CierraDic | Token::AbreLlave | Token::CierraLlave => {}
            }
        }
        self.ops.limpiar();
        Ok(p.lexer.lector.soltar_origen())
    }

    /// Ruta rápida: ejecuta directamente de la ventana del lector los operadores cuyos operandos son
    /// todos números escritos sin rarezas. Se para en lo primero que no lo sea o cuando queda poco,
    /// y devuelve cuántos bytes ha consumido; el camino normal sigue desde ahí.
    fn ventana(&mut self, v: &[u8]) -> Resultado<usize> {
        let mut i = 0;
        let Some(tope) = v.len().checked_sub(48) else { return Ok(0) };
        while i < tope {
            match v[i] {
                b' ' | b'\n' | b'\r' | b'\t' => i += 1,
                b'0'..=b'9' | b'-' | b'.' => {
                    let Some((x, n)) = numero(&v[i..i + 40]) else { return Ok(i) };
                    if self.ops.nums.len() >= TOPE_OPERANDOS {
                        self.ops.limpiar();
                    }
                    self.ops.nums.push(x);
                    i += n;
                }
                b'a'..=b'z' | b'A'..=b'Z' => {
                    let n = 1 + v[i + 1..i + 40].iter().take_while(|&&c| es_regular(c)).count();
                    if n > 3 || &v[i..i + n] == b"BI" {
                        return Ok(i); // `true`, `BI`, palabras largas…: por el camino normal
                    }
                    self.ejecutar(&v[i..i + n])?;
                    self.ops.limpiar();
                    i += n;
                }
                _ => return Ok(i),
            }
        }
        Ok(i)
    }

    /// Cierra los `q` que queden abiertos por encima de `hasta`.
    pub fn cerrar_pila(&mut self, hasta: usize) -> Resultado<()> {
        self.q_perdidos = 0;
        while self.pila.len() > hasta {
            self.restaurar()?;
        }
        Ok(())
    }
}

fn es_blanco(c: u8) -> bool {
    matches!(c, b' ' | b'\n' | b'\r' | b'\t' | 0x0c | 0x00)
}

fn es_regular(c: u8) -> bool {
    !es_blanco(c) && !matches!(c, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%')
}

const POTENCIAS: [f64; 19] =
    [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18];

/// Un número sin rarezas al principio de `v` y su longitud. Con menos de 2^53 en las cifras, dividir
/// por la potencia de diez redondea igual que un análisis decimal exacto.
#[inline]
fn numero(v: &[u8]) -> Option<(f64, usize)> {
    let neg = v[0] == b'-';
    let ini = neg as usize;
    let mut i = ini;
    let mut m = 0u64;
    let mut punto = usize::MAX;
    while i < v.len() {
        let c = v[i];
        let d = c.wrapping_sub(b'0');
        if d < 10 {
            m = m.wrapping_mul(10).wrapping_add(d as u64);
        } else if c == b'.' && punto == usize::MAX {
            punto = i;
        } else {
            break;
        }
        i += 1;
    }
    let cifras = i - ini - (punto != usize::MAX) as usize;
    if cifras == 0 || cifras > 18 || m >= 1 << 53 || i == v.len() || es_regular(v[i]) {
        return None;
    }
    let mut x = m as f64;
    if punto != usize::MAX {
        x /= POTENCIAS[i - 1 - punto];
    }
    Some((if neg { -x } else { x }, i))
}

/// Salta una imagen en línea: el diccionario hasta `ID` y los datos hasta `EI`.
fn saltar_imagen_en_linea<O: Origen>(p: &mut Parser<O>) -> Resultado<()> {
    loop {
        match p.token()? {
            Token::Fin => return Ok(()),
            Token::Palabra(w) if w.es(b"ID") => break,
            _ => {}
        }
    }
    // Tras `ID` va un blanco y luego datos binarios: se busca `EI` entre blancos.
    let lx = &mut p.lexer.lector;
    lx.siguiente()?;
    let mut previo = b' ';
    loop {
        let Some(c) = lx.siguiente()? else { return Ok(()) };
        if c == b'E' && es_blanco(previo) && lx.mirar()? == Some(b'I') {
            lx.avanzar();
            match lx.mirar()? {
                None => return Ok(()),
                Some(d) if es_blanco(d) => return Ok(()),
                _ => {}
            }
        }
        previo = c;
    }
}

/// Dibuja el contenido de una página en una capa de `ancho` × `alto`, con `base` como matriz de usuario
/// a píxel. Devuelve también los avisos de lo que la página usa y aún no se dibuja.
pub fn dibujar_pagina(
    doc: &Documento,
    pagina: &Pagina,
    base: Matriz,
    ancho: usize,
    alto: usize,
    reparto: Reparto,
) -> Resultado<(Capa, Avisos)> {
    let dic = doc.dic_pagina(pagina)?;
    let flujos = flujos_de(doc, dic.como_dic().and_then(|d| d.get(b"Contents")))?;
    let origen = Contenidos { doc, flujos, siguiente: 0, actual: None, roto: false };
    let mut it = Interprete::new(doc, reparto, base, ancho, alto);
    let origen = it.ejecutar_origen(origen)?;
    it.cerrar_pila(0)?;
    if origen.roto {
        it.avisos.insert("algún content stream no se pudo leer entero");
    }
    let avisos = std::mem::take(&mut it.avisos);
    Ok((it.destino.capa_final(reparto)?, avisos))
}
