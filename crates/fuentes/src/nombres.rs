//! Nombres de glifos: codificaciones estándar y paso a Unicode (Adobe Glyph List).

use std::collections::HashMap;
use std::sync::OnceLock;

/// Codificaciones con nombre de una fuente simple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codificacion {
    Estandar,
    Win,
    Mac,
    /// Las propias de Symbol y ZapfDingbats.
    Symbol,
    Dingbats,
}

fn tablas() -> &'static [Vec<&'static str>] {
    static T: OnceLock<Vec<Vec<&'static str>>> = OnceLock::new();
    T.get_or_init(|| include_str!("../datos/codigos.txt").lines().map(|l| l.split_ascii_whitespace().collect()).collect())
}

impl Codificacion {
    pub fn de_nombre(n: &[u8]) -> Option<Codificacion> {
        Some(match n {
            b"StandardEncoding" => Codificacion::Estandar,
            b"WinAnsiEncoding" => Codificacion::Win,
            b"MacRomanEncoding" => Codificacion::Mac,
            _ => return None,
        })
    }

    /// El nombre del glifo de un código.
    pub fn nombre(self, c: u8) -> Option<&'static str> {
        let n = *tablas().get(self as usize)?.get(c as usize)?;
        (n != ".notdef").then_some(n)
    }

    /// El código de un nombre.
    pub fn codigo(self, n: &str) -> Option<u8> {
        static INV: [OnceLock<HashMap<&'static str, u8>>; 5] = [const { OnceLock::new() }; 5];
        let mapa = INV.get(self as usize)?.get_or_init(|| {
            let mut m = HashMap::with_capacity(256);
            if let Some(t) = tablas().get(self as usize) {
                for (i, &s) in t.iter().enumerate() {
                    if s != ".notdef" {
                        m.entry(s).or_insert(i as u8);
                    }
                }
            }
            m
        });
        mapa.get(n).copied()
    }
}

/// La lista de Adobe, ordenada por nombre: (nombre, códigos separados por `+`).
fn agl() -> &'static [(&'static str, &'static str)] {
    static T: OnceLock<Vec<(&'static str, &'static str)>> = OnceLock::new();
    T.get_or_init(|| include_str!("../datos/agl.txt").lines().filter_map(|l| l.split_once(' ')).collect())
}

/// El primer carácter Unicode de un nombre de glifo, sin reservar `String`.
pub fn unicode_primer_de(n: &str) -> Option<u32> {
    if n.len() == 1 {
        let b = n.as_bytes()[0];
        if b.is_ascii_alphabetic() {
            return Some(b as u32);
        }
    }
    let t = agl();
    if let Ok(i) = t.binary_search_by(|x| x.0.cmp(n)) {
        let primero = t[i].1.split('+').next()?;
        return u32::from_str_radix(primero, 16).ok().filter(|&u| char::from_u32(u).is_some());
    }
    if let Some((a, _)) = n.split_once('.')
        && !a.is_empty()
    {
        return unicode_primer_de(a);
    }
    if let Some((primero, _)) = n.split_once('_') {
        // Debe corresponder a una secuencia válida de nombres igual que `unicode_de`.
        let u = unicode_primer_de(primero)?;
        if n.split('_').skip(1).all(|p| unicode_primer_de(p).is_some()) {
            return Some(u);
        }
        return None;
    }
    let hexa = |h: &str| -> Option<u32> {
        if h.bytes().all(|c| c.is_ascii_hexdigit()) { u32::from_str_radix(h, 16).ok() } else { None }
    };
    if let Some(h) = n.strip_prefix("uni")
        && h.len() >= 4
        && h.len().is_multiple_of(4)
        && h.is_ascii()
    {
        let u0 = hexa(&h[..4]).filter(|&u| char::from_u32(u).is_some())?;
        if (1..h.len() / 4).all(|i| hexa(&h[i * 4..i * 4 + 4]).and_then(char::from_u32).is_some()) {
            return Some(u0);
        }
        return None;
    }
    let h = n.strip_prefix('u').filter(|h| (4..=6).contains(&h.len()))?;
    hexa(h).filter(|&u| char::from_u32(u).is_some())
}

/// El texto Unicode de un nombre de glifo: de la lista, `uniXXXX`, `uXXXXX`, o lo de antes del punto.
pub fn unicode_de(n: &str) -> Option<String> {
    let t = agl();
    if let Ok(i) = t.binary_search_by(|x| x.0.cmp(n)) {
        return t[i].1.split('+').map(|h| u32::from_str_radix(h, 16).ok().and_then(char::from_u32)).collect();
    }
    if let Some((a, _)) = n.split_once('.')
        && !a.is_empty()
    {
        return unicode_de(a);
    }
    if n.contains('_') {
        return n.split('_').map(unicode_de).collect();
    }
    let hexa = |h: &str| -> Option<u32> {
        if h.bytes().all(|c| c.is_ascii_hexdigit()) { u32::from_str_radix(h, 16).ok() } else { None }
    };
    if let Some(h) = n.strip_prefix("uni")
        && h.len() >= 4
        && h.len().is_multiple_of(4)
        && h.is_ascii()
    {
        return (0..h.len() / 4).map(|i| hexa(&h[i * 4..i * 4 + 4]).and_then(char::from_u32)).collect();
    }
    let h = n.strip_prefix('u').filter(|h| (4..=6).contains(&h.len()))?;
    hexa(h).and_then(char::from_u32).map(String::from)
}

/// Los nombres que puede tener un carácter.
pub fn nombres_de(u: u32) -> impl Iterator<Item = &'static str> {
    static T: OnceLock<HashMap<u32, Vec<&'static str>>> = OnceLock::new();
    let t = T.get_or_init(|| {
        let mut m: HashMap<u32, Vec<&'static str>> = HashMap::new();
        for (n, h) in agl() {
            if let Ok(u) = u32::from_str_radix(h, 16) {
                m.entry(u).or_default().push(n);
            }
        }
        m
    });
    t.get(&u).into_iter().flatten().copied()
}

/// Orden de los glifos de Macintosh (tabla `post`).
pub fn mac() -> &'static [&'static str] {
    static T: OnceLock<Vec<&'static str>> = OnceLock::new();
    T.get_or_init(|| include_str!("../datos/mac.txt").split_ascii_whitespace().collect())
}

/// Las cadenas estándar de CFF y los dos charset expertos.
pub fn cff() -> &'static (Vec<&'static str>, [Vec<u16>; 2]) {
    static T: OnceLock<(Vec<&'static str>, [Vec<u16>; 2])> = OnceLock::new();
    T.get_or_init(|| {
        let mut l = include_str!("../datos/cff.txt").lines();
        let s = l.next().unwrap_or("").split_ascii_whitespace().collect();
        let mut sids = || l.next().unwrap_or("").split_ascii_whitespace().filter_map(|n| n.parse().ok()).collect();
        (s, [sids(), sids()])
    })
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn unicode() {
        assert_eq!(unicode_de("A").as_deref(), Some("A"));
        assert_eq!(unicode_de("ntilde").as_deref(), Some("ñ"));
        assert_eq!(unicode_de("uni00F1").as_deref(), Some("ñ"));
        assert_eq!(unicode_de("u1F600").as_deref(), Some("😀"));
        assert_eq!(unicode_de("f_i.alt").as_deref(), Some("fi"));
        assert_eq!(unicode_de("noexiste"), None);
        assert!(nombres_de(0xf1).any(|n| n == "ntilde"));
        for n in ["A", "z", "ntilde", "uni00F1", "u1F600", "f_i.alt", "A.sc", "noexiste", "f_noexiste", "uni0041XXXX"] {
            assert_eq!(
                unicode_primer_de(n),
                unicode_de(n).and_then(|s| s.chars().next()).map(|c| c as u32),
                "{n}"
            );
        }
    }

    #[test]
    fn codigos() {
        assert_eq!(Codificacion::Win.nombre(0x80), Some("Euro"));
        assert_eq!(Codificacion::Estandar.nombre(0xe1), Some("AE"));
        assert_eq!(Codificacion::Mac.codigo("ntilde"), Some(0x96));
        assert_eq!(Codificacion::Win.nombre(3), None);
        assert_eq!((cff().0.len(), cff().1[0].len(), cff().1[1].len(), mac().len()), (391, 166, 87, 258));
    }
}
