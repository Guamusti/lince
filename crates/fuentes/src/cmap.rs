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

/// Mapas predefinidos con reglas propias (ISO 32000-1, tabla 118).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Predefinido {
    #[default]
    Ninguno,
    /// Dos bytes por código y el CID es el código.
    Identidad,
    /// Colección Adobe-Japan1 con claves UTF-16BE / UCS-2 (`UniJIS-UTF16-H/V`, `UniJIS-UCS2-*`).
    UniJis { media: bool },
    /// Shift-JIS (`90ms-RKSJ-H/V`, `90msp-RKSJ-H/V`, `83pv-RKSJ-H`, etc.).
    ShiftJis { prop: bool },
    /// EUC-JP (`EUC-H`, `EUC-V`).
    EucJp,
    /// JIS X 0208 en crudo (`H`, `V`).
    Jis,
    /// GBK / GB2312 (`GBK-EUC-H/V`, `GBKp-EUC-H/V`, `GB-EUC-H/V`, `GBpc-EUC-H/V`, `GBK2K-H/V`).
    Gbk { prop: bool },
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
    pre: Predefinido,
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

/// Busca (ku, ten) en 0..94 × 0..94 en la tabla JIS X 0208 / CP932.
fn jis0208(ku: usize, ten: usize) -> Option<u32> {
    const TABLA: &[u8] = include_bytes!("../datos/jis0208.bin");
    if ku >= 94 || ten >= 94 {
        return None;
    }
    let idx = (ku * 94 + ten) * 2;
    let u = u16::from_le_bytes([*TABLA.get(idx)?, *TABLA.get(idx + 1)?]) as u32;
    (u != 0).then_some(u)
}

/// Convierte un par de bytes Shift-JIS a Unicode vía JIS X 0208 / CP932.
fn shift_jis_a_unicode(b1: u8, b2: u8) -> Option<u32> {
    if !matches!(b1, 0x81..=0x9f | 0xe0..=0xfc) || !matches!(b2, 0x40..=0x7e | 0x80..=0xfc) {
        return None;
    }
    let s1 = if b1 <= 0x9f { b1 - 0x71 } else { b1 - 0xb1 };
    let (j1, j2) = if b2 >= 0x9f {
        (2 * s1 + 2, b2 - 0x7e)
    } else {
        (2 * s1 + 1, b2 - if b2 >= 0x80 { 0x20 } else { 0x1f })
    };
    let ku = j1.checked_sub(0x21)? as usize;
    let ten = j2.checked_sub(0x21)? as usize;
    jis0208(ku, ten)
}

/// Convierte un par de bytes GBK / GB2312 a Unicode.
fn gbk_a_unicode(b1: u8, b2: u8) -> Option<u32> {
    const TABLA: &[u8] = include_bytes!("../datos/gbk.bin");
    if !(0x81..=0xfe).contains(&b1) || !(0x40..=0xfe).contains(&b2) || b2 == 0x7f {
        return None;
    }
    let col = (b2 - 0x40 - u8::from(b2 > 0x7f)) as usize;
    let idx = ((b1 - 0x81) as usize * 190 + col) * 2;
    let u = u16::from_le_bytes([*TABLA.get(idx)?, *TABLA.get(idx + 1)?]) as u32;
    (u != 0).then_some(u)
}

impl CMap {
    pub fn identidad(vertical: bool) -> CMap {
        CMap { vertical, pre: Predefinido::Identidad, ..Default::default() }
    }

    /// Uno predefinido por su nombre, si se admite. El segundo valor dice si sus
    /// códigos son Unicode (UCS-2 o UTF-16) en vez de CIDs.
    pub fn predefinido(n: &str) -> Option<(CMap, bool)> {
        let vertical = n.ends_with("-V") || n == "V";
        if matches!(n, "Identity-H" | "Identity-V") {
            return Some((CMap::identidad(vertical), false));
        }
        if n.starts_with("UniJIS") && (n.contains("UTF16") || n.contains("UCS2")) {
            return Some((CMap { vertical, pre: Predefinido::UniJis { media: n.contains("-HW-") }, ..Default::default() }, true));
        }
        if n.contains("RKSJ") {
            return Some((CMap { vertical, pre: Predefinido::ShiftJis { prop: n.contains("msp") }, ..Default::default() }, false));
        }
        if matches!(n, "EUC-H" | "EUC-V") {
            return Some((CMap { vertical, pre: Predefinido::EucJp, ..Default::default() }, false));
        }
        if matches!(n, "H" | "V") {
            return Some((CMap { vertical, pre: Predefinido::Jis, ..Default::default() }, false));
        }
        if n.starts_with("GB") && (n.contains("EUC") || n.starts_with("GBK2K")) {
            return Some((CMap { vertical, pre: Predefinido::Gbk { prop: n.starts_with("GBKp") }, ..Default::default() }, false));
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
        if m.pre == Predefinido::Identidad && !m.cids.is_empty() {
            m.pre = Predefinido::Ninguno;
        }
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
        if s.is_empty() {
            return (0, 0);
        }
        if self.espacios.is_empty() {
            return match self.pre {
                Predefinido::UniJis { .. } => Self::unijis().siguiente(s),
                Predefinido::ShiftJis { .. } => {
                    let b0 = s[0];
                    if s.len() >= 2
                        && matches!(b0, 0x81..=0x9f | 0xe0..=0xfc)
                        && matches!(s[1], 0x40..=0x7e | 0x80..=0xfc)
                    {
                        ((b0 as u32) << 8 | s[1] as u32, 2)
                    } else {
                        (b0 as u32, 1)
                    }
                }
                Predefinido::EucJp => {
                    let b0 = s[0];
                    if b0 == 0x8e && s.len() >= 2 && (0xa1..=0xdf).contains(&s[1]) {
                        ((b0 as u32) << 8 | s[1] as u32, 2)
                    } else if b0 == 0x8f
                        && s.len() >= 3
                        && (0xa1..=0xfe).contains(&s[1])
                        && (0xa1..=0xfe).contains(&s[2])
                    {
                        ((b0 as u32) << 16 | (s[1] as u32) << 8 | s[2] as u32, 3)
                    } else if (0xa1..=0xfe).contains(&b0) && s.len() >= 2 && (0xa1..=0xfe).contains(&s[1]) {
                        ((b0 as u32) << 8 | s[1] as u32, 2)
                    } else {
                        (b0 as u32, 1)
                    }
                }
                Predefinido::Jis => {
                    if s.len() >= 2 && (0x21..=0x7e).contains(&s[0]) && (0x21..=0x7e).contains(&s[1]) {
                        ((s[0] as u32) << 8 | s[1] as u32, 2)
                    } else {
                        (s[0] as u32, 1)
                    }
                }
                Predefinido::Gbk { .. } => {
                    let b0 = s[0];
                    if s.len() >= 2 && (0x81..=0xfe).contains(&b0) && (0x40..=0xfe).contains(&s[1]) && s[1] != 0x7f {
                        ((b0 as u32) << 8 | s[1] as u32, 2)
                    } else {
                        (b0 as u32, 1)
                    }
                }
                Predefinido::Identidad | Predefinido::Ninguno => {
                    let n = s.len().min(2);
                    (valor(&s[..n]), n)
                }
            };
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

    /// Invierte `UniJIS-UTF16-H` para obtener el carácter Unicode canónico de un CID de Adobe-Japan1.
    /// Cuando varios puntos comparten CID (p. ej. radicales Kangxi `U+2E80..U+2FDF` e ideogramas
    /// unificados `U+4E00..U+9FFF`), se prefiere el ideograma o carácter BMP estándar.
    pub fn unijis_a_unicode(cid: u32) -> Option<u32> {
        static INV: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
        let tabla = INV.get_or_init(|| {
            let prioridad = |u: u32| -> u8 {
                match u {
                    0x0020..=0x2e7f | 0x3000..=0x9fff | 0xff00..=0xffef => 3,
                    0x2e80..=0x2fdf | 0xf900..=0xfaff => 1,
                    0..=0xffff => 2,
                    _ => 1,
                }
            };
            let m = Self::unijis();
            let max_cid =
                m.cids.iter().filter_map(|r| r.cid.checked_add(r.b.saturating_sub(r.a))).filter(|&c| c < 65536).max().unwrap_or(0) as usize;
            let mut v = vec![0u32; max_cid + 1];
            let mut prio = vec![0u8; max_cid + 1];
            for r in &m.cids {
                let n = r.b.saturating_sub(r.a);
                for k in 0..=n {
                    let Some(c) = r.cid.checked_add(k).map(|c| c as usize).filter(|&c| c < v.len()) else {
                        break;
                    };
                    let cod = r.a + k;
                    let u = if r.bytes == 4 {
                        let par = [(cod >> 16) as u16, cod as u16];
                        char::decode_utf16(par).next().and_then(Result::ok).map(|ch| ch as u32)
                    } else {
                        char::from_u32(cod).map(|ch| ch as u32)
                    };
                    if let Some(u) = u {
                        let p = prioridad(u);
                        if p > prio[c] {
                            v[c] = u;
                            prio[c] = p;
                        }
                    }
                }
            }
            v
        });
        tabla.get(cid as usize).copied().filter(|&u| u != 0)
    }

    /// Si este CMap predefinido sabe traducir sus códigos directamente a Unicode.
    pub fn tiene_unicode(&self) -> bool {
        matches!(
            self.pre,
            Predefinido::ShiftJis { .. } | Predefinido::EucJp | Predefinido::Jis | Predefinido::Gbk { .. }
        )
    }

    /// Traduce un código de un CMap CJK heredado (Shift-JIS, EUC-JP, JIS, GBK) a su carácter Unicode.
    pub fn unicode_predefinido(&self, codigo: u32, bytes: usize) -> Option<u32> {
        match (self.pre, bytes) {
            (Predefinido::ShiftJis { .. }, 1) => match codigo {
                0x20..=0x7e => Some(codigo),
                0xa1..=0xdf => Some(0xff61 + (codigo - 0xa1)),
                _ => None,
            },
            (Predefinido::ShiftJis { .. }, 2) => shift_jis_a_unicode((codigo >> 8) as u8, codigo as u8),
            (Predefinido::EucJp, 1) => (0x20..=0x7e).contains(&codigo).then_some(codigo),
            (Predefinido::EucJp, 2) => {
                let (b1, b2) = ((codigo >> 8) as u8, codigo as u8);
                if b1 == 0x8e && (0xa1..=0xdf).contains(&b2) {
                    Some(0xff61 + (b2 - 0xa1) as u32)
                } else if (0xa1..=0xfe).contains(&b1) && (0xa1..=0xfe).contains(&b2) {
                    jis0208((b1 - 0xa1) as usize, (b2 - 0xa1) as usize)
                } else {
                    None
                }
            }
            (Predefinido::Jis, 2) => {
                let (b1, b2) = ((codigo >> 8) as u8, codigo as u8);
                if (0x21..=0x7e).contains(&b1) && (0x21..=0x7e).contains(&b2) {
                    jis0208((b1 - 0x21) as usize, (b2 - 0x21) as usize)
                } else {
                    None
                }
            }
            (Predefinido::Gbk { .. }, 1) => (0x20..=0x7e).contains(&codigo).then_some(codigo),
            (Predefinido::Gbk { .. }, 2) => gbk_a_unicode((codigo >> 8) as u8, codigo as u8),
            _ => None,
        }
    }

    /// En estos mapas los CID sirven también para buscar métricas y glifos incrustados.
    pub fn tiene_tabla_cid(&self) -> bool {
        matches!(
            self.pre,
            Predefinido::UniJis { .. } | Predefinido::ShiftJis { .. } | Predefinido::EucJp | Predefinido::Jis
        ) || !self.cids.is_empty()
    }

    pub fn cid(&self, codigo: u32, bytes: usize) -> u32 {
        if self.pre == Predefinido::Identidad {
            return codigo;
        }
        let i = self.cids.partition_point(|r| (r.bytes as usize, r.a) <= (bytes, codigo));
        if let Some(r) = i.checked_sub(1).map(|i| self.cids[i])
            && r.bytes as usize == bytes
            && codigo <= r.b
        {
            return r.cid.wrapping_add(codigo - r.a);
        }
        match self.pre {
            Predefinido::UniJis { media: true } if bytes == 2 && (0x20..=0x7e).contains(&codigo) => 231 + (codigo - 0x20),
            Predefinido::UniJis { .. } => Self::unijis().cid(codigo, bytes),
            Predefinido::ShiftJis { prop } => match bytes {
                1 if (0x20..=0x7e).contains(&codigo) => (if prop { 1 } else { 231 }) + (codigo - 0x20),
                1 if (0xa1..=0xdf).contains(&codigo) => 326 + (codigo - 0xa1),
                2 => self.unicode_predefinido(codigo, 2).map_or(0, |u| Self::unijis().cid(u, 2)),
                _ => 0,
            },
            Predefinido::EucJp => match bytes {
                1 if (0x20..=0x7e).contains(&codigo) => 231 + (codigo - 0x20),
                2 if (codigo >> 8) == 0x8e && (0xa1..=0xdf).contains(&(codigo & 0xff)) => 326 + ((codigo & 0xff) - 0xa1),
                2 => self.unicode_predefinido(codigo, 2).map_or(0, |u| Self::unijis().cid(u, 2)),
                _ => 0,
            },
            Predefinido::Jis => self.unicode_predefinido(codigo, bytes).map_or(0, |u| Self::unijis().cid(u, 2)),
            Predefinido::Gbk { prop } => match bytes {
                1 if codigo == 0x20 => if prop { 1 } else { 7716 },
                1 if (0x21..=0x7e).contains(&codigo) => if prop { 1 + (codigo - 0x20) } else { 814 + (codigo - 0x21) },
                _ => codigo,
            },
            Predefinido::Ninguno if self.cids.is_empty() => {
                // Hay quien escribe los CIDs con `bfchar`.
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

    #[test]
    fn cmaps_cjk_heredados() {
        // Shift-JIS horizontal y vertical (`90ms-RKSJ-H` / `90ms-RKSJ-V`)
        let (sjis, u) = CMap::predefinido("90ms-RKSJ-V").expect("Shift-JIS");
        assert!(!u && sjis.vertical && sjis.tiene_unicode());
        assert_eq!(sjis.siguiente(b"a\x82\xa0"), (0x61, 1));
        assert_eq!(sjis.unicode_predefinido(0x61, 1), Some('a' as u32));
        assert_eq!(sjis.cid(0x61, 1), 296);
        assert_eq!(sjis.siguiente(b"\x82\xa0"), (0x82a0, 2));
        assert_eq!(sjis.unicode_predefinido(0x82a0, 2), Some('あ' as u32));
        assert_eq!(sjis.cid(0x82a0, 2), 843);
        assert_eq!(sjis.siguiente(b"\xb1"), (0xb1, 1));
        assert_eq!(sjis.unicode_predefinido(0xb1, 1), Some('ｱ' as u32));
        assert_eq!(sjis.cid(0xb1, 1), 342);

        // EUC-JP (`EUC-H`)
        let (euc, _) = CMap::predefinido("EUC-H").expect("EUC-JP");
        assert!(!euc.vertical && euc.tiene_unicode());
        assert_eq!(euc.siguiente(b"\xa4\xa2\xa4\xa4"), (0xa4a2, 2));
        assert_eq!(euc.unicode_predefinido(0xa4a2, 2), Some('あ' as u32));
        assert_eq!(euc.cid(0xa4a2, 2), 843);
        assert_eq!(euc.siguiente(b"\x8e\xb1"), (0x8eb1, 2));
        assert_eq!(euc.unicode_predefinido(0x8eb1, 2), Some('ｱ' as u32));

        let (media, _) = CMap::predefinido("UniJIS-UCS2-HW-H").expect("UniJIS-HW");
        assert_eq!(media.cid(0x41, 2), 264);
        assert_eq!(media.cid(0x3042, 2), 843);
        assert_eq!(sjis.siguiente(&[]), (0, 0));

        // UniJIS vertical
        let (uv, uu) = CMap::predefinido("UniJIS-UTF16-V").expect("UniJIS-V");
        assert!(uv.vertical && uu && uv.tiene_tabla_cid());
        assert_eq!(uv.cid(0x3042, 2), 843);

        // GBK / GBKp-EUC-H
        let (gbk, _) = CMap::predefinido("GBKp-EUC-H").expect("GBKp");
        assert!(gbk.tiene_unicode());
        assert_eq!(gbk.siguiente(b"\xce\xd2"), (0xced2, 2));
        assert_eq!(gbk.unicode_predefinido(0xced2, 2), Some('我' as u32));
        assert_eq!(gbk.cid(0x20, 1), 1);
        let (gbk_hw, _) = CMap::predefinido("GBK-EUC-H").expect("GBK");
        assert_eq!(gbk_hw.cid(0x20, 1), 7716);
        assert_eq!(gbk_hw.cid(0x21, 1), 814);
    }

    #[test]
    fn unijis_inverso_cids_a_unicode() {
        assert_eq!(CMap::unijis_a_unicode(843), Some('あ' as u32));
        assert_eq!(CMap::unijis_a_unicode(3467), Some('備' as u32));
        assert_eq!(CMap::unijis_a_unicode(2015), Some('考' as u32));
        assert_eq!(CMap::unijis_a_unicode(639), Some('：' as u32));
        // Kanji que también tienen radical Kangxi (`U+2Fxx`) deben devolver el ideograma unificado.
        let (m, _) = CMap::predefinido("UniJIS-UTF16-H").expect("UniJIS");
        for kanji in ['日', '金', '行', '人', '見', '文'] {
            let cid = m.cid(kanji as u32, 2);
            assert_eq!(CMap::unijis_a_unicode(cid), Some(kanji as u32), "kanji {kanji} (cid {cid})");
        }
        assert_eq!(CMap::unijis_a_unicode(0), None);
        assert_eq!(CMap::unijis_a_unicode(999_999), None);
    }
}
