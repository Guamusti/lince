//! Tabla `cmap` de una fuente sfnt: de carácter a glifo.

use crate::lee::{u8_en, u16_en, u32_en};

/// Una subtabla de `cmap`: dónde empieza y su formato.
#[derive(Clone, Copy, Debug)]
pub struct Carta {
    pub plataforma: u16,
    pub codificacion: u16,
    inicio: usize,
    formato: u16,
}

/// Las subtablas de una tabla `cmap`.
pub fn cartas(t: &[u8]) -> Vec<Carta> {
    let n = u16_en(t, 2).unwrap_or(0) as usize;
    (0..n)
        .filter_map(|i| {
            let e = 4 + 8 * i;
            let inicio = u32_en(t, e + 4)? as usize;
            Some(Carta { plataforma: u16_en(t, e)?, codificacion: u16_en(t, e + 2)?, inicio, formato: u16_en(t, inicio)? })
        })
        .collect()
}

impl Carta {
    /// El glifo de un código, si lo tiene y no es el 0.
    pub fn glifo(&self, t: &[u8], c: u32) -> Option<u32> {
        let d = t.get(self.inicio..)?;
        let g = match self.formato {
            0 => u8_en(d, 6 + usize::try_from(c).ok().filter(|&c| c < 256)?)? as u32,
            2 => dos(d, c)?,
            4 => cuatro(d, u16::try_from(c).ok()?)?,
            6 => {
                let i = c.checked_sub(u16_en(d, 6)? as u32)?;
                if i >= u16_en(d, 8)? as u32 {
                    return None;
                }
                u16_en(d, 10 + 2 * i as usize)? as u32
            }
            10 => {
                let i = c.checked_sub(u32_en(d, 12)?)?;
                if i >= u32_en(d, 16)? {
                    return None;
                }
                u16_en(d, 20 + 2 * i as usize)? as u32
            }
            f @ (12 | 13) => {
                let (mut a, mut b) = (0usize, u32_en(d, 12)? as usize);
                b = b.min(d.len() / 12);
                loop {
                    if a >= b {
                        return None;
                    }
                    let m = (a + b) / 2;
                    let (x, y, g) = (u32_en(d, 16 + 12 * m)?, u32_en(d, 20 + 12 * m)?, u32_en(d, 24 + 12 * m)?);
                    if c < x {
                        b = m;
                    } else if c > y {
                        a = m + 1;
                    } else {
                        break if f == 12 { g.checked_add(c - x)? } else { g };
                    }
                }
            }
            _ => return None,
        };
        (g != 0).then_some(g)
    }
}

fn dos(d: &[u8], c: u32) -> Option<u32> {
    let (alto, bajo) = ((c >> 8) as usize & 0xff, c & 0xff);
    let clave = |b: usize| u16_en(d, 6 + 2 * b).map(|k| k as usize / 8);
    // Un byte suelto usa la subcabecera 0.
    let k = if c < 256 { 0 } else { clave(alto)? };
    if c < 256 && clave(c as usize)? != 0 {
        return None;
    }
    let s = 518 + 8 * k;
    let i = bajo.checked_sub(u16_en(d, s)? as u32)?;
    if i >= u16_en(d, s + 2)? as u32 {
        return None;
    }
    let g = u16_en(d, s + 6 + u16_en(d, s + 6)? as usize + 2 * i as usize)?;
    Some(if g == 0 { 0 } else { g.wrapping_add(u16_en(d, s + 4)?) as u32 })
}

fn cuatro(d: &[u8], c: u16) -> Option<u32> {
    let n = u16_en(d, 6)? as usize / 2;
    // El primer segmento que termina en `c` o después.
    let (mut a, mut b) = (0, n);
    while a < b {
        let m = (a + b) / 2;
        if u16_en(d, 14 + 2 * m)? < c { a = m + 1 } else { b = m }
    }
    if a == n {
        return None;
    }
    let (ini, delta, r) = (16 + 2 * n + 2 * a, 16 + 4 * n + 2 * a, 16 + 6 * n + 2 * a);
    let x = u16_en(d, ini)?;
    if c < x {
        return None;
    }
    let (delta, rango) = (u16_en(d, delta)?, u16_en(d, r)? as usize);
    if rango == 0 || rango == 0xffff {
        return Some(c.wrapping_add(delta) as u32);
    }
    let g = u16_en(d, r + rango + 2 * (c - x) as usize)?;
    Some(if g == 0 { 0 } else { g.wrapping_add(delta) as u32 })
}
