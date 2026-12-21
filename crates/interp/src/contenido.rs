//! Bucle del intérprete sobre los content streams de una página, leídos en streaming.

use std::collections::BTreeSet;

use filtros::{ErrorFiltro, Origen};
use raster::{Lienzo, Matriz, Punto, Regla, Trayecto};
use sintaxis::{Documento, Flujo, Lector, Lexer, Objeto, Pagina, Palabra, Parser, Resultado, Token};

use crate::estado::{Color, Espacio, Estado};

/// Profundidad máxima de `q` anidados; los que pasen se cuentan pero no guardan estado.
const TOPE_Q: usize = 1 << 16;
/// Operandos máximos acumulados antes de un operador (los de más se descartan).
const TOPE_OPERANDOS: usize = 1 << 16;

/// Lo que la página usa y el motor aún no dibuja. Ordenado, sin repetir.
pub type Avisos = BTreeSet<&'static str>;

/// Los content streams de la página, uno tras otro, separados por un blanco.
struct Contenidos<'a> {
    doc: &'a Documento,
    flujos: Vec<Flujo>,
    siguiente: usize,
    actual: Option<Box<dyn Origen + Send>>,
    avisos: Vec<String>,
}

impl Origen for Contenidos<'_> {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        loop {
            if let Some(o) = self.actual.as_mut() {
                match o.leer(buf) {
                    Ok(0) => self.actual = None,
                    Ok(n) => return Ok(n),
                    Err(e) => {
                        // Un stream roto no tumba la página: se sigue con el siguiente.
                        self.avisos.push(e.0);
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
                Err(e) => self.avisos.push(e.0),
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

struct Interprete<'a> {
    lienzo: &'a mut Lienzo,
    estado: Estado,
    pila: Vec<Estado>,
    q_perdidos: usize,
    trayecto: Trayecto,
    operandos: Vec<Objeto>,
    avisos: Avisos,
}

impl Interprete<'_> {
    fn num(&self, i: usize) -> Option<f64> {
        let n = self.operandos.len();
        // Los operandos se cuentan desde el final: así sobran los de más por delante.
        self.operandos.get(n.checked_sub(i)?).and_then(Objeto::como_numero).filter(|v| v.is_finite())
    }

    /// Los últimos `k` operandos como números, o `None` si falta alguno.
    fn nums<const K: usize>(&self) -> Option<[f64; K]> {
        let mut r = [0.0; K];
        for (i, v) in r.iter_mut().enumerate() {
            *v = self.num(K - i)?;
        }
        Some(r)
    }

    fn punto(&self, x: f64, y: f64) -> Punto {
        self.estado.ctm.aplicar(Punto::new(x, y))
    }

    fn rellenar(&mut self, regla: Regla) {
        self.trayecto.terminar();
        let Color(c) = self.estado.relleno;
        self.lienzo.rellenar(&self.trayecto, regla, c, 1.0);
    }

    fn color(&mut self, espacio: Espacio, trazo: bool) {
        let k = espacio.componentes();
        let mut c = [0.0f64; 4];
        for (i, v) in c.iter_mut().enumerate().take(k) {
            *v = self.num(k - i).unwrap_or(0.0);
        }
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
        let e = match self.operandos.last().and_then(Objeto::como_nombre).map(|n| n.bytes()) {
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

    fn ejecutar(&mut self, op: Palabra) {
        match op.bytes() {
            // Estado gráfico
            b"q" => {
                if self.pila.len() < TOPE_Q {
                    self.pila.push(self.estado.clone());
                } else {
                    self.q_perdidos += 1;
                }
            }
            b"Q" => {
                if self.q_perdidos > 0 {
                    self.q_perdidos -= 1;
                } else if let Some(e) = self.pila.pop() {
                    self.estado = e;
                }
            }
            b"cm" => {
                if let Some([a, b, c, d, e, f]) = self.nums::<6>() {
                    self.estado.ctm = self.estado.ctm.tras(&Matriz::new(a, b, c, d, e, f));
                }
            }
            b"w" => {
                if let Some(w) = self.num(1) {
                    self.estado.grosor = w;
                }
            }
            b"J" => {
                if let Some(v) = self.num(1) {
                    self.estado.remate = v as i64;
                }
            }
            b"j" => {
                if let Some(v) = self.num(1) {
                    self.estado.union = v as i64;
                }
            }
            b"M" | b"d" | b"ri" | b"i" => {}
            b"gs" => {
                self.avisos.insert("ExtGState (fase 5)");
            }
            // Construcción de paths
            b"m" => {
                if let Some([x, y]) = self.nums::<2>() {
                    let p = self.punto(x, y);
                    self.trayecto.mover(p);
                }
            }
            b"l" => {
                if let Some([x, y]) = self.nums::<2>() {
                    let p = self.punto(x, y);
                    self.trayecto.linea(p);
                }
            }
            b"c" => {
                if let Some([x1, y1, x2, y2, x3, y3]) = self.nums::<6>() {
                    let (p1, p2, p3) = (self.punto(x1, y1), self.punto(x2, y2), self.punto(x3, y3));
                    self.trayecto.curva(p1, p2, p3);
                }
            }
            b"v" => {
                if let Some([x2, y2, x3, y3]) = self.nums::<4>() {
                    let (p2, p3) = (self.punto(x2, y2), self.punto(x3, y3));
                    let p1 = self.trayecto.actual().unwrap_or(p3);
                    self.trayecto.curva(p1, p2, p3);
                }
            }
            b"y" => {
                if let Some([x1, y1, x3, y3]) = self.nums::<4>() {
                    let (p1, p3) = (self.punto(x1, y1), self.punto(x3, y3));
                    self.trayecto.curva(p1, p3, p3);
                }
            }
            b"h" => self.trayecto.cerrar(),
            b"re" => {
                if let Some([x, y, w, h]) = self.nums::<4>() {
                    let p = [self.punto(x, y), self.punto(x + w, y), self.punto(x + w, y + h), self.punto(x, y + h)];
                    self.trayecto.mover(p[0]);
                    for q in &p[1..] {
                        self.trayecto.linea(*q);
                    }
                    self.trayecto.cerrar();
                }
            }
            // Pintado
            b"f" | b"F" => {
                self.rellenar(Regla::NoNulo);
                self.trayecto.vaciar();
            }
            b"f*" => {
                self.rellenar(Regla::ParImpar);
                self.trayecto.vaciar();
            }
            b"B" | b"b" | b"B*" | b"b*" => {
                if op.bytes()[0] == b'b' {
                    self.trayecto.cerrar();
                }
                self.rellenar(if op.bytes().ends_with(b"*") { Regla::ParImpar } else { Regla::NoNulo });
                self.avisos.insert("trazos (fase 3)");
                self.trayecto.vaciar();
            }
            b"S" | b"s" => {
                self.avisos.insert("trazos (fase 3)");
                self.trayecto.vaciar();
            }
            b"n" => self.trayecto.vaciar(),
            b"W" | b"W*" => {
                self.avisos.insert("recortes (fase 3)");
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
                if matches!(self.operandos.last(), Some(Objeto::Nombre(_))) {
                    self.avisos.insert("patrones (fase 6)");
                } else {
                    self.color(self.estado.espacio_relleno, false);
                }
            }
            b"SC" | b"SCN" => {
                if matches!(self.operandos.last(), Some(Objeto::Nombre(_))) {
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
    }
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
        if c == b'E' && sintaxis_blanco(previo) && lx.mirar()? == Some(b'I') {
            lx.avanzar();
            match lx.mirar()? {
                None => return Ok(()),
                Some(d) if sintaxis_blanco(d) => return Ok(()),
                _ => {}
            }
        }
        previo = c;
    }
}

fn sintaxis_blanco(c: u8) -> bool {
    matches!(c, b' ' | b'\n' | b'\r' | b'\t' | 0x0c | 0x00)
}

/// Dibuja el contenido de una página en el lienzo, con `base` como matriz de usuario a píxel.
/// Devuelve los avisos de lo que la página usa y aún no se dibuja.
pub fn dibujar_pagina(doc: &Documento, pagina: &Pagina, base: Matriz, lienzo: &mut Lienzo) -> Resultado<Avisos> {
    let dic = doc.dic_pagina(pagina)?;
    let flujos = flujos_de(doc, dic.como_dic().and_then(|d| d.get(b"Contents")))?;
    let origen = Contenidos { doc, flujos, siguiente: 0, actual: None, avisos: vec![] };
    let mut p = Parser::new(Lexer::new(Lector::new(origen, 0)), false);
    let mut it = Interprete {
        lienzo,
        estado: Estado::new(base),
        pila: Vec::new(),
        q_perdidos: 0,
        trayecto: Trayecto::new(),
        operandos: Vec::new(),
        avisos: Avisos::new(),
    };
    loop {
        let t = match p.token() {
            Ok(t) => t,
            Err(_) => {
                it.avisos.insert("content stream ilegible: se dibuja hasta el error");
                break;
            }
        };
        match t {
            Token::Fin => break,
            Token::Palabra(w) => {
                if w.es(b"true") || w.es(b"false") || w.es(b"null") {
                    it.operandos.push(match w.bytes() {
                        b"true" => Objeto::Bool(true),
                        b"false" => Objeto::Bool(false),
                        _ => Objeto::Nulo,
                    });
                    continue;
                }
                if w.es(b"BI") {
                    if saltar_imagen_en_linea(&mut p).is_err() {
                        break;
                    }
                    it.avisos.insert("imágenes en línea (fase 5)");
                } else {
                    it.ejecutar(w);
                }
                it.operandos.clear();
            }
            Token::AbreArray | Token::AbreDic => match p.objeto_desde(t) {
                Ok(o) => it.operandos.push(o),
                Err(_) => break,
            },
            Token::Entero(i) => it.operandos.push(Objeto::Entero(i)),
            Token::Real(r) => it.operandos.push(Objeto::Real(r)),
            Token::Cadena(s) => it.operandos.push(Objeto::Cadena(s)),
            Token::Nombre(n) => it.operandos.push(Objeto::Nombre(n)),
            Token::CierraArray | Token::CierraDic | Token::AbreLlave | Token::CierraLlave => {}
        }
        if it.operandos.len() > TOPE_OPERANDOS {
            it.operandos.clear();
        }
    }
    if !p.lexer.lector.origen().avisos.is_empty() {
        it.avisos.insert("algún content stream no se pudo leer entero");
    }
    Ok(it.avisos)
}
