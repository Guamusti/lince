//! Fuentes (ISO 32000-1, 9): programas TrueType, CFF y Type1, codificaciones, CMaps y las 14 estándar.
//!
//! Aquí no se sabe nada de objetos PDF: entran bytes y salen contornos, en unidades de texto (1 = el
//! tamaño de la fuente). Sin ajuste a la rejilla de pantalla. Algunos compuestos TrueType usan instrucciones para formar sus trazos.

mod carta;
mod cff;
mod cmap;
mod estandar;
mod lee;
mod nombres;
mod truetype;
mod type1;
mod type2;

pub use cmap::CMap;
pub use estandar::{Estilo, estandar, japonesa, unicode_de_glifo};
pub use nombres::{Codificacion, unicode_de, unicode_primer_de};

/// Un tramo de contorno.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seg {
    Mover([f64; 2]),
    Linea([f64; 2]),
    Curva([f64; 6]),
}

/// El contorno de un glifo. Todos los subpaths se cierran.
#[derive(Debug, Clone, Default)]
pub struct Contorno {
    pub segs: Vec<Seg>,
}

impl Contorno {
    /// Caja de los puntos de control: (x0, y0, x1, y1).
    pub fn caja(&self) -> Option<[f64; 4]> {
        let mut c = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        let mut meter = |p: &[f64]| {
            for q in p.as_chunks::<2>().0 {
                c = [c[0].min(q[0]), c[1].min(q[1]), c[2].max(q[0]), c[3].max(q[1])];
            }
        };
        for s in &self.segs {
            match s {
                Seg::Mover(p) | Seg::Linea(p) => meter(p),
                Seg::Curva(p) => meter(p),
            }
        }
        (c[0] <= c[2]).then_some(c)
    }

    /// Transforma todos los puntos con [a b c d e f].
    fn por(mut self, m: &[f64; 6]) -> Contorno {
        let f = |p: &mut [f64]| {
            for q in p.as_chunks_mut::<2>().0 {
                let (x, y) = (q[0], q[1]);
                q[0] = m[0] * x + m[2] * y + m[4];
                q[1] = m[1] * x + m[3] * y + m[5];
            }
        };
        for s in &mut self.segs {
            match s {
                Seg::Mover(p) | Seg::Linea(p) => f(p),
                Seg::Curva(p) => f(p),
            }
        }
        self
    }
}

/// Un programa de fuente abierto.
#[allow(clippy::large_enum_variant)] // hay uno por fuente
pub enum Programa {
    TrueType(truetype::TrueType),
    Cff(cff::Cff),
    Type1(type1::Type1),
}

impl Programa {
    /// Reconoce el formato por sus primeros bytes: lo que declara el PDF no siempre es verdad.
    pub fn abrir(d: Vec<u8>) -> Option<Programa> {
        match d.get(..4)? {
            [0, 1, 0, 0] | b"true" | b"ttcf" => truetype::TrueType::abrir(std::borrow::Cow::Owned(d)).map(Programa::TrueType),
            b"OTTO" => {
                let t = truetype::TrueType::abrir(std::borrow::Cow::Owned(d))?;
                let c = cff::Cff::abrir(t.tabla(b"CFF ")?.to_vec())?;
                Some(Programa::Cff(c))
            }
            [1, _, _, 1..=4] => cff::Cff::abrir(d).map(Programa::Cff),
            [0x80, 1, ..] | b"%!PS" | b"%!Fo" => type1::Type1::abrir(&d).map(Programa::Type1),
            _ => type1::Type1::abrir(&d)
                .map(Programa::Type1)
                .or_else(|| cff::Cff::abrir(d.clone()).map(Programa::Cff))
                .or_else(|| truetype::TrueType::abrir(std::borrow::Cow::Owned(d)).map(Programa::TrueType)),
        }
    }

    /// Abre un programa incrustado en el binario sin copiar sus bytes cuando es TrueType.
    pub fn abrir_estatico(d: &'static [u8]) -> Option<Programa> {
        match d.get(..4)? {
            [0, 1, 0, 0] | b"true" | b"ttcf" => {
                truetype::TrueType::abrir(std::borrow::Cow::Borrowed(d)).map(Programa::TrueType)
            }
            [0x80, 1, ..] | b"%!PS" | b"%!Fo" => type1::Type1::abrir(d).map(Programa::Type1),
            _ => Self::abrir(d.to_vec()),
        }
    }

    pub fn glifos(&self) -> usize {
        match self {
            Programa::TrueType(t) => t.glifos(),
            Programa::Cff(c) => c.glifos(),
            Programa::Type1(t) => t.glifos(),
        }
    }

    /// El contorno de un glifo, en unidades de texto. Uno roto o que no existe queda vacío.
    pub fn contorno(&self, gid: u32) -> Contorno {
        match self {
            Programa::TrueType(t) => t.contorno(gid),
            Programa::Cff(c) => c.contorno(gid),
            Programa::Type1(t) => t.contorno(gid),
        }
    }

    /// Avance horizontal del propio programa, en unidades de texto.
    pub fn avance(&self, gid: u32) -> Option<f64> {
        match self {
            Programa::TrueType(t) => t.avance(gid),
            Programa::Cff(c) => c.avance(gid),
            Programa::Type1(t) => t.avance(gid),
        }
    }

    pub fn por_nombre(&self, n: &str) -> Option<u32> {
        match self {
            Programa::TrueType(t) => t.por_nombre(n),
            Programa::Cff(c) => c.por_nombre(n),
            Programa::Type1(t) => t.por_nombre(n),
        }
    }

    /// El glifo de un código según la codificación de dentro del programa.
    pub fn por_codigo(&self, c: u8) -> Option<u32> {
        match self {
            Programa::TrueType(t) => t.simbolo(c),
            Programa::Cff(f) => f.por_codigo(c),
            Programa::Type1(t) => t.por_codigo(c),
        }
    }

    /// El glifo de un carácter Unicode.
    pub fn por_unicode(&self, u: u32) -> Option<u32> {
        match self {
            Programa::TrueType(t) => t.por_unicode(u),
            _ => nombres::nombres_de(u).find_map(|n| self.por_nombre(n)),
        }
    }

    /// El glifo de un CID, sin contar `/CIDToGIDMap`.
    pub fn por_cid(&self, cid: u32) -> Option<u32> {
        match self {
            Programa::Cff(c) => c.por_cid(cid),
            _ => Some(cid),
        }
    }

    /// El glifo de un código de una fuente simple TrueType (ISO 32000-1, 9.6.6.4).
    pub fn truetype_simple(&self, codigo: u8, nombre: Option<&str>, simbolica: bool) -> Option<u32> {
        let Programa::TrueType(t) = self else { return None };
        t.simple(codigo, nombre, simbolica)
    }

    pub fn es_truetype(&self) -> bool {
        matches!(self, Programa::TrueType(_))
    }
}
