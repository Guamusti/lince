//! Los filtros de texto y los antiguos: ASCIIHex, ASCII85, RunLength y LZW.

use crate::{ErrorFiltro, Origen};

/// Lee de otro origen byte a byte, con memoria intermedia.
pub struct Bytes<O: Origen> {
    o: O,
    b: Vec<u8>,
    i: usize,
    n: usize,
}

impl<O: Origen> Bytes<O> {
    pub fn new(o: O) -> Self {
        Bytes { o, b: vec![0; 1 << 14], i: 0, n: 0 }
    }
    #[inline]
    pub fn uno(&mut self) -> Result<Option<u8>, ErrorFiltro> {
        if self.i == self.n {
            self.n = self.o.leer(&mut self.b)?;
            self.i = 0;
            if self.n == 0 {
                return Ok(None);
            }
        }
        self.i += 1;
        Ok(Some(self.b[self.i - 1]))
    }

    /// Bytes ya leídos del origen pero aún no consumidos.
    pub fn sobrante(&self) -> &[u8] {
        &self.b[self.i..self.n]
    }
}

/// Un filtro que produce su salida a golpes de pocos bytes.
pub trait Golpe {
    /// Añade algo a `sal`. `false` al terminar.
    fn golpe(&mut self, sal: &mut Vec<u8>) -> Result<bool, ErrorFiltro>;
}

/// Convierte un [`Golpe`] en [`Origen`].
pub struct PorGolpes<G: Golpe> {
    g: G,
    sal: Vec<u8>,
    pos: usize,
    fin: bool,
}

impl<G: Golpe> PorGolpes<G> {
    pub fn new(g: G) -> Self {
        PorGolpes { g, sal: Vec::new(), pos: 0, fin: false }
    }
}

impl<G: Golpe> Origen for PorGolpes<G> {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        if self.pos == self.sal.len() {
            self.sal.clear();
            self.pos = 0;
            while !self.fin && self.sal.len() < buf.len().min(1 << 14) {
                self.fin = !self.g.golpe(&mut self.sal)?;
            }
        }
        let r = &self.sal[self.pos..];
        let n = r.len().min(buf.len());
        buf[..n].copy_from_slice(&r[..n]);
        self.pos += n;
        Ok(n)
    }
}

pub struct Hex<O: Origen>(pub Bytes<O>);

impl<O: Origen> Hex<O> {
    pub fn sobrante(&self) -> Vec<u8> {
        self.0.sobrante().to_vec()
    }
}

impl<O: Origen> Golpe for Hex<O> {
    fn golpe(&mut self, sal: &mut Vec<u8>) -> Result<bool, ErrorFiltro> {
        let mut alto = None;
        loop {
            let c = self.0.uno()?;
            let v = match c {
                None | Some(b'>') => {
                    // Una cifra suelta al final vale como si siguiera un 0.
                    sal.extend(alto);
                    return Ok(false);
                }
                Some(c) => match (c as char).to_digit(16) {
                    Some(v) => v as u8,
                    None => continue,
                },
            };
            match alto {
                None => alto = Some(v << 4),
                Some(a) => {
                    sal.push(a | v);
                    return Ok(true);
                }
            }
        }
    }
}

pub struct A85<O: Origen>(pub Bytes<O>);

impl<O: Origen> A85<O> {
    pub fn sobrante(&self) -> Vec<u8> {
        self.0.sobrante().to_vec()
    }
}

impl<O: Origen> Golpe for A85<O> {
    fn golpe(&mut self, sal: &mut Vec<u8>) -> Result<bool, ErrorFiltro> {
        let (mut v, mut n) = (0u32, 0);
        loop {
            match self.0.uno()? {
                Some(b'z') if n == 0 => {
                    sal.extend([0; 4]);
                    return Ok(true);
                }
                Some(c @ b'!'..=b'u') => {
                    v = v.wrapping_mul(85).wrapping_add((c - b'!') as u32);
                    n += 1;
                    if n == 5 {
                        sal.extend(v.to_be_bytes());
                        return Ok(true);
                    }
                }
                None => {
                    if n > 1 {
                        for _ in n..5 {
                            v = v.wrapping_mul(85).wrapping_add(84);
                        }
                        sal.extend(&v.to_be_bytes()[..n - 1]);
                    }
                    return Ok(false);
                }
                Some(b'~') => {
                    let _ = self.0.uno()?; // consumir el `>` de `~>` si está
                    if n > 1 {
                        for _ in n..5 {
                            v = v.wrapping_mul(85).wrapping_add(84);
                        }
                        sal.extend(&v.to_be_bytes()[..n - 1]);
                    }
                    return Ok(false);
                }
                _ => {}
            }
        }
    }
}

pub struct Tiradas<O: Origen>(pub Bytes<O>);

impl<O: Origen> Tiradas<O> {
    pub fn sobrante(&self) -> Vec<u8> {
        self.0.sobrante().to_vec()
    }
}

impl<O: Origen> Golpe for Tiradas<O> {
    fn golpe(&mut self, sal: &mut Vec<u8>) -> Result<bool, ErrorFiltro> {
        match self.0.uno()? {
            None | Some(128) => Ok(false),
            Some(n @ 0..=127) => {
                for _ in 0..=n {
                    let Some(c) = self.0.uno()? else { return Ok(false) };
                    sal.push(c);
                }
                Ok(true)
            }
            Some(n) => {
                let Some(c) = self.0.uno()? else { return Ok(false) };
                sal.resize(sal.len() + 257 - n as usize, c);
                Ok(true)
            }
        }
    }
}

pub struct Lzw<O: Origen> {
    o: Bytes<O>,
    /// `/EarlyChange`: el código crece una entrada antes.
    antes: usize,
    acum: u32,
    hay: u32,
    ancho: u32,
    /// Cada entrada: la anterior de la que sale, su último byte y su longitud.
    tabla: Vec<(u16, u8, u16)>,
    previo: Option<u16>,
}

impl<O: Origen> Lzw<O> {
    pub fn new(o: O, antes: bool) -> Self {
        let mut l =
            Lzw { o: Bytes::new(o), antes: antes as usize, acum: 0, hay: 0, ancho: 9, tabla: Vec::new(), previo: None };
        l.vaciar();
        l
    }
    fn vaciar(&mut self) {
        self.tabla.clear();
        self.tabla.extend((0..258u16).map(|i| (0, i as u8, 1)));
        self.ancho = 9;
        self.previo = None;
    }
    /// Escribe la cadena de un código y da su primer byte.
    fn cadena(&self, mut c: u16, sal: &mut Vec<u8>) -> u8 {
        let n = self.tabla[c as usize].2 as usize;
        let ini = sal.len();
        sal.resize(ini + n, 0);
        for k in (0..n).rev() {
            let (p, b, _) = self.tabla[c as usize];
            sal[ini + k] = b;
            c = p;
        }
        sal[ini]
    }

    pub fn sobrante(&self) -> Vec<u8> {
        let n_bytes = (self.hay / 8) as usize;
        let mut sal = Vec::with_capacity(n_bytes + self.o.sobrante().len());
        for j in (0..n_bytes).rev() {
            sal.push(((self.acum >> (j * 8)) & 0xff) as u8);
        }
        sal.extend_from_slice(self.o.sobrante());
        sal
    }
}

impl<O: Origen> Golpe for Lzw<O> {
    fn golpe(&mut self, sal: &mut Vec<u8>) -> Result<bool, ErrorFiltro> {
        while self.hay < self.ancho {
            let Some(b) = self.o.uno()? else { return Ok(false) };
            self.acum = self.acum << 8 | b as u32;
            self.hay += 8;
        }
        self.hay -= self.ancho;
        let c = (self.acum >> self.hay) as u16 & ((1 << self.ancho) - 1);
        if c == 257 {
            return Ok(false);
        }
        if c == 256 {
            self.vaciar();
            return Ok(true);
        }
        let n = self.tabla.len();
        if c as usize > n || (c as usize == n && self.previo.is_none()) {
            return Ok(false); // datos corruptos: vale lo que haya salido
        }
        let primero = if (c as usize) < n {
            self.cadena(c, sal)
        } else {
            // El código que se define a sí mismo.
            let p = self.previo.unwrap_or(0);
            let b = self.cadena(p, sal);
            sal.push(b);
            b
        };
        if let Some(p) = self.previo
            && n < 4096
        {
            self.tabla.push((p, primero, self.tabla[p as usize].2.saturating_add(1)));
        }
        self.previo = Some(c);
        let n = self.tabla.len() + self.antes;
        self.ancho = if n >= 2048 {
            12
        } else if n >= 1024 {
            11
        } else if n >= 512 {
            10
        } else {
            9
        };
        Ok(true)
    }
}
