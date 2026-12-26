//! CMaps: de los bytes de una cadena a códigos, y de códigos a CIDs o a texto Unicode.

/// Rangos como mucho: un CMap hostil no se come la memoria.
const TOPE_RANGOS: usize = 1 << 20;

#[derive(Debug, Clone, Copy)]
struct Rango {
    bytes: u8,
    a: u32,
    b: u32,
    cid: u32,
}

/// Un CMap.
#[derive(Debug, Clone, Default)]
pub struct CMap {
    pub vertical: bool,
    /// Espacios de códigos: (bytes, primero, último).
    espacios: Vec<(u8, u32, u32)>,
    cids: Vec<Rango>,
    /// Códigos a texto (`bfchar` y `bfrange`): (a, b, texto del primero en UTF-16).
    textos: Vec<(u32, u32, Vec<u16>)>,
    /// Dos bytes por código y el CID es el código.
    identidad: bool,
    /// Tabla compartida de la colección Adobe-Japan1, con claves UTF-16BE.
    japon: bool,
}

#[derive(Debug, PartialEq)]
enum Pieza<'a> {
    Hexa(Vec<u8>),
    Palabra(&'a [u8]),
    Abre,
    Cierra,
}

struct Piezas<'a> {
    d: &'a [u8],
    i: usize,
}

fn corta(c: u8) -> bool {
    c.is_ascii_whitespace() || matches!(c, 0 | b'<' | b'>' | b'[' | b']' | b'/' | b'(' | b')' | b'%' | b'{' | b'}')
}

impl<'a> Iterator for Piezas<'a> {
    type Item = Pieza<'a>;
    fn next(&mut self) -> Option<Pieza<'a>> {
        loop {
            let c = *self.d.get(self.i)?;
            let ini = self.i;
            self.i += 1;
            match c {
                b'%' => {
                    while self.d.get(self.i).is_some_and(|c| !matches!(c, b'\n' | b'\r')) {
                        self.i += 1;
                    }
                }
                b'<' if self.d.get(self.i) == Some(&b'<') => self.i += 1,
                b'<' => return Some(Pieza::Hexa(self.hexa())),
                b'[' => return Some(Pieza::Abre),
                b']' => return Some(Pieza::Cierra),
                b'(' => {
                    // Las cadenas no hacen falta: se saltan enteras.
                    let mut n = 1;
                    while n > 0 {
                        match self.d.get(self.i)? {
                            b'\\' => self.i += 1,
                            b'(' => n += 1,
                            b')' => n -= 1,
                            _ => {}
                        }
                        self.i += 1;
                    }
                }
                c if c != b'/' && corta(c) => {}
                _ => {
                    while self.d.get(self.i).is_some_and(|&c| !corta(c)) {
                        self.i += 1;
                    }
                    return Some(Pieza::Palabra(&self.d[ini..self.i]));
                }
            }
        }
    }
}

impl Piezas<'_> {
    fn hexa(&mut self) -> Vec<u8> {
        let mut v = Vec::new();
        let mut medio = None;
        while let Some(&c) = self.d.get(self.i) {
            self.i += 1;
            if c == b'>' {
                break;
            }
            if let Some(h) = (c as char).to_digit(16) {
                match medio.take() {
                    None => medio = Some(h),
                    Some(a) => v.push((a << 4 | h) as u8),
                }
            }
        }
        v.extend(medio.map(|a| (a << 4) as u8));
        v
    }
}

fn valor(v: &[u8]) -> u32 {
    v.iter().take(4).fold(0, |a, &b| a << 8 | b as u32)
}

fn utf16(v: &[u8]) -> Vec<u16> {
    match v {
        [a] => vec![*a as u16],
        v => v.as_chunks::<2>().0.iter().take(64).map(|p| u16::from_be_bytes([p[0], p[1]])).collect(),
    }
}

impl CMap {
    pub fn identidad(vertical: bool) -> CMap {
        CMap { vertical, identidad: true, ..Default::default() }
    }

    /// Uno predefinido por su nombre, si se admite. El segundo valor dice si sus
    /// códigos son Unicode (UCS-2 o UTF-16) en vez de CIDs.
    pub fn predefinido(n: &str) -> Option<(CMap, bool)> {
        let vertical = n.ends_with("-V");
        if matches!(n, "Identity-H" | "Identity-V") {
            return Some((CMap::identidad(vertical), false));
        }
        if n == "UniJIS-UTF16-H" {
            return Some((CMap { japon: true, ..Default::default() }, true));
        }
        (n.contains("UCS2") || n.contains("UTF16")).then(|| (CMap::identidad(vertical), true))
    }

    /// Lee un CMap incrustado o un `/ToUnicode`. `base`: el de `usecmap`, si lo hay.
    pub fn leer(d: &[u8], base: Option<CMap>) -> CMap {
        let mut m = base.unwrap_or_default();
        let mut p = Piezas { d, i: 0 };
        let mut anterior = Pieza::Abre;
        while let Some(x) = p.next() {
            match &x {
                Pieza::Palabra(b"begincodespacerange") => m.pares(&mut p, |m, a, b| {
                    if a.len() == b.len() && (1..=4).contains(&a.len()) {
                        m.espacios.push((a.len() as u8, valor(a), valor(b)));
                    }
                }),
                Pieza::Palabra(b"begincidrange") => m.con_numero(&mut p, true),
                Pieza::Palabra(b"begincidchar") => m.con_numero(&mut p, false),
                Pieza::Palabra(b"beginbfchar") => m.pares(&mut p, |m, a, b| m.textos.push((valor(a), valor(a), utf16(b)))),
                Pieza::Palabra(b"beginbfrange") => m.rangos_de_texto(&mut p),
                Pieza::Palabra(n) if anterior == Pieza::Palabra(b"/WMode") => m.vertical = *n == b"1",
                _ => {}
            }
            anterior = x;
        }
        m.identidad &= m.cids.is_empty();
        m.cids.sort_by_key(|r| (r.bytes, r.a));
        m.textos.sort_by_key(|r| r.0);
        m
    }

    fn cabe(&self) -> bool {
        self.espacios.len() + self.cids.len() + self.textos.len() < TOPE_RANGOS
    }

    fn pares(&mut self, p: &mut Piezas, mut f: impl FnMut(&mut CMap, &[u8], &[u8])) {
        while let Some(Pieza::Hexa(a)) = p.next() {
            let Some(Pieza::Hexa(b)) = p.next() else { return };
            if self.cabe() {
                f(self, &a, &b);
            }
        }
    }

    fn con_numero(&mut self, p: &mut Piezas, rango: bool) {
        while let Some(Pieza::Hexa(a)) = p.next() {
            let b = if rango {
                let Some(Pieza::Hexa(b)) = p.next() else { return };
                b
            } else {
                a.clone()
            };
            let Some(Pieza::Palabra(n)) = p.next() else { return };
            let Some(cid) = std::str::from_utf8(n).ok().and_then(|s| s.parse().ok()) else { return };
            if self.cabe() && a.len() == b.len() {
                self.cids.push(Rango { bytes: a.len() as u8, a: valor(&a), b: valor(&b), cid });
            }
        }
    }

    fn rangos_de_texto(&mut self, p: &mut Piezas) {
        while let Some(Pieza::Hexa(a)) = p.next() {
            let Some(Pieza::Hexa(b)) = p.next() else { return };
            let (a, b) = (valor(&a), valor(&b));
            match p.next() {
                Some(Pieza::Hexa(t)) => {
                    if self.cabe() {
                        self.textos.push((a, b, utf16(&t)));
                    }
                }
                Some(Pieza::Abre) => {
                    let mut c = a;
                    while let Some(Pieza::Hexa(t)) = p.next() {
                        if c <= b && self.cabe() {
                            self.textos.push((c, c, utf16(&t)));
                        }
                        c = c.saturating_add(1);
                    }
                }
                _ => return,
            }
        }
    }

    /// El siguiente código de una cadena: (código, bytes que ocupa).
    pub fn siguiente(&self, s: &[u8]) -> (u32, usize) {
        if self.japon && self.espacios.is_empty() {
            return Self::unijis().siguiente(s);
        }
        if self.espacios.is_empty() {
            let n = s.len().min(2);
            return (valor(&s[..n]), n);
        }
        let mut c = 0;
        for n in 1..=s.len().min(4) {
            c = c << 8 | s[n - 1] as u32;
            // Cada byte tiene que caer en su rango.
            let dentro = |&(k, a, b): &(u8, u32, u32)| {
                let x = |v: u32, j: usize| v >> (8 * j) & 0xff;
                k as usize == n && (0..n).all(|j| (x(a, j)..=x(b, j)).contains(&x(c, j)))
            };
            if self.espacios.iter().any(dentro) {
                return (c, n);
            }
        }
        // Fuera de todo rango: se come lo que mida el más corto.
        let n = self.espacios.iter().map(|e| e.0 as usize).min().unwrap_or(1).min(s.len());
        (valor(&s[..n]), n)
    }

    fn unijis() -> &'static Self {
        static TABLA: std::sync::OnceLock<CMap> = std::sync::OnceLock::new();
        TABLA.get_or_init(|| Self::leer(include_bytes!("../datos/UniJIS-UTF16-H"), None))
    }

    /// En estos mapas los CID sirven también para buscar métricas y glifos incrustados.
    pub fn tiene_tabla_cid(&self) -> bool {
        self.japon || !self.cids.is_empty()
    }

    pub fn cid(&self, codigo: u32, bytes: usize) -> u32 {
        if self.identidad {
            return codigo;
        }
        let i = self.cids.partition_point(|r| (r.bytes as usize, r.a) <= (bytes, codigo));
        match i.checked_sub(1).map(|i| self.cids[i]) {
            Some(r) if r.bytes as usize == bytes && codigo <= r.b => r.cid.wrapping_add(codigo - r.a),
            _ if self.japon => Self::unijis().cid(codigo, bytes),
            // Hay quien escribe los CIDs con `bfchar`.
            None if self.cids.is_empty() => {
                let i = self.textos.partition_point(|r| r.0 <= codigo);
                match i.checked_sub(1).map(|i| &self.textos[i]) {
                    Some((a, b, t)) if codigo <= *b => t.last().map_or(0, |&t| t as u32 + codigo - a),
                    _ => 0,
                }
            }
            _ => 0,
        }
    }

    /// El texto de un código, si el CMap es de los que lo dan.
    pub fn texto(&self, codigo: u32) -> Option<String> {
        let i = self.textos.partition_point(|r| r.0 <= codigo);
        let (a, b, t) = &self.textos[i.checked_sub(1)?];
        if codigo > *b {
            return None;
        }
        let mut t = t.clone();
        let u = t.last_mut()?;
        *u = u.wrapping_add((codigo - a) as u16);
        Some(String::from_utf16_lossy(&t))
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn cmap_mixto() {
        let m = CMap::leer(
            b"/WMode 1 def 2 begincodespacerange <00> <80> <8140> <9ffc> endcodespacerange
              1 begincidrange <20> <7e> 1 endcidrange 2 begincidchar <8140> 633 <8142> 700 endcidchar
              1 beginbfrange <20> <7e> <0020> endbfrange 1 beginbfrange <8140> <8141> [<3000> <D83DDE00>] endbfrange",
            None,
        );
        assert!(m.vertical);
        assert_eq!(m.siguiente(b"A\x81\x40"), (0x41, 1));
        assert_eq!(m.siguiente(b"\x81\x40"), (0x8140, 2));
        assert_eq!(m.siguiente(b"\xff\x40"), (0xff, 1));
        assert_eq!((m.cid(0x41, 1), m.cid(0x8142, 2), m.cid(0x8141, 2)), (34, 700, 0));
        assert_eq!(m.texto(0x41).as_deref(), Some("A"));
        assert_eq!(m.texto(0x8141).as_deref(), Some("😀"));
    }

    #[test]
    fn unijis_distingue_cid_y_unicode() {
        let (m, unicode) = CMap::predefinido("UniJIS-UTF16-H").expect("CMap japonés");
        assert!(unicode && m.tiene_tabla_cid());
        assert_eq!(m.cid(0x5c, 2), 97);
        assert_eq!(m.cid(0x3042, 2), 843);
        assert_eq!(m.siguiente(&[0xd8, 0x2c, 0xdd, 0x32, 0, 65]), (0xd82cdd32, 4));
        assert_eq!(m.cid(0xd82cdd32, 4), 12269);
        assert_eq!(m.siguiente(&[0xd8, 0x2c, 0, 65]).1, 2);
    }

    #[test]
    fn identidad() {
        let m = CMap::identidad(false);
        assert_eq!(m.siguiente(b"\x12\x34\x56"), (0x1234, 2));
        assert_eq!(m.cid(0x1234, 2), 0x1234);
    }
}
