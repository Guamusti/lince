//! CCITTFaxDecode: fax de los grupos 3 (una y dos dimensiones) y 4 (ITU T.4 y T.6).

use crate::simples::{Bytes, Golpe};
use crate::{ErrorFiltro, Origen};

/// Parámetros de `/DecodeParms`.
#[derive(Debug, Clone, Copy)]
pub struct ParametrosFax {
    /// Menor que 0: grupo 4. 0: grupo 3 de una dimensión. Mayor: de dos.
    pub k: i64,
    pub columnas: usize,
    /// 0 si no se sabe.
    pub filas: usize,
    pub negro_es_uno: bool,
    pub alinear: bool,
}

/// (longitud, código, tirada). Terminación (0 a 63) y composición (64 en adelante).
#[rustfmt::skip]
const BLANCOS: [(u8, u16, u16); 91] = [
    (8,0x35,0),(6,0x07,1),(4,0x07,2),(4,0x08,3),(4,0x0b,4),(4,0x0c,5),(4,0x0e,6),(4,0x0f,7),(5,0x13,8),(5,0x14,9),
    (5,0x07,10),(5,0x08,11),(6,0x08,12),(6,0x03,13),(6,0x34,14),(6,0x35,15),(6,0x2a,16),(6,0x2b,17),(7,0x27,18),
    (7,0x0c,19),(7,0x08,20),(7,0x17,21),(7,0x03,22),(7,0x04,23),(7,0x28,24),(7,0x2b,25),(7,0x13,26),(7,0x24,27),
    (7,0x18,28),(8,0x02,29),(8,0x03,30),(8,0x1a,31),(8,0x1b,32),(8,0x12,33),(8,0x13,34),(8,0x14,35),(8,0x15,36),
    (8,0x16,37),(8,0x17,38),(8,0x28,39),(8,0x29,40),(8,0x2a,41),(8,0x2b,42),(8,0x2c,43),(8,0x2d,44),(8,0x04,45),
    (8,0x05,46),(8,0x0a,47),(8,0x0b,48),(8,0x52,49),(8,0x53,50),(8,0x54,51),(8,0x55,52),(8,0x24,53),(8,0x25,54),
    (8,0x58,55),(8,0x59,56),(8,0x5a,57),(8,0x5b,58),(8,0x4a,59),(8,0x4b,60),(8,0x32,61),(8,0x33,62),(8,0x34,63),
    (5,0x1b,64),(5,0x12,128),(6,0x17,192),(7,0x37,256),(8,0x36,320),(8,0x37,384),(8,0x64,448),(8,0x65,512),
    (8,0x68,576),(8,0x67,640),(9,0xcc,704),(9,0xcd,768),(9,0xd2,832),(9,0xd3,896),(9,0xd4,960),(9,0xd5,1024),
    (9,0xd6,1088),(9,0xd7,1152),(9,0xd8,1216),(9,0xd9,1280),(9,0xda,1344),(9,0xdb,1408),(9,0x98,1472),(9,0x99,1536),
    (9,0x9a,1600),(6,0x18,1664),(9,0x9b,1728),
];

#[rustfmt::skip]
const NEGROS: [(u8, u16, u16); 91] = [
    (10,0x37,0),(3,0x02,1),(2,0x03,2),(2,0x02,3),(3,0x03,4),(4,0x03,5),(4,0x02,6),(5,0x03,7),(6,0x05,8),(6,0x04,9),
    (7,0x04,10),(7,0x05,11),(7,0x07,12),(8,0x04,13),(8,0x07,14),(9,0x18,15),(10,0x17,16),(10,0x18,17),(10,0x08,18),
    (11,0x67,19),(11,0x68,20),(11,0x6c,21),(11,0x37,22),(11,0x28,23),(11,0x17,24),(11,0x18,25),(12,0xca,26),
    (12,0xcb,27),(12,0xcc,28),(12,0xcd,29),(12,0x68,30),(12,0x69,31),(12,0x6a,32),(12,0x6b,33),(12,0xd2,34),
    (12,0xd3,35),(12,0xd4,36),(12,0xd5,37),(12,0xd6,38),(12,0xd7,39),(12,0x6c,40),(12,0x6d,41),(12,0xda,42),
    (12,0xdb,43),(12,0x54,44),(12,0x55,45),(12,0x56,46),(12,0x57,47),(12,0x64,48),(12,0x65,49),(12,0x52,50),
    (12,0x53,51),(12,0x24,52),(12,0x37,53),(12,0x38,54),(12,0x27,55),(12,0x28,56),(12,0x58,57),(12,0x59,58),
    (12,0x2b,59),(12,0x2c,60),(12,0x5a,61),(12,0x66,62),(12,0x67,63),
    (10,0x0f,64),(12,0xc8,128),(12,0xc9,192),(12,0x5b,256),(12,0x33,320),(12,0x34,384),(12,0x35,448),(13,0x6c,512),
    (13,0x6d,576),(13,0x4a,640),(13,0x4b,704),(13,0x4c,768),(13,0x4d,832),(13,0x72,896),(13,0x73,960),(13,0x74,1024),
    (13,0x75,1088),(13,0x76,1152),(13,0x77,1216),(13,0x52,1280),(13,0x53,1344),(13,0x54,1408),(13,0x55,1472),
    (13,0x5a,1536),(13,0x5b,1600),(13,0x64,1664),(13,0x65,1728),
];

/// Comunes a los dos colores.
#[rustfmt::skip]
const LARGAS: [(u8, u16, u16); 13] = [
    (11,0x08,1792),(11,0x0c,1856),(11,0x0d,1920),(12,0x12,1984),(12,0x13,2048),(12,0x14,2112),(12,0x15,2176),
    (12,0x16,2240),(12,0x17,2304),(12,0x1c,2368),(12,0x1d,2432),(12,0x1e,2496),(12,0x1f,2560),
];

/// Tabla de 13 bits: (longitud, tirada).
fn tabla(t: &[(u8, u16, u16)]) -> Vec<(u8, u16)> {
    let mut v = vec![(0, 0); 1 << 13];
    for &(l, c, n) in t.iter().chain(&LARGAS) {
        let ini = (c as usize) << (13 - l);
        v[ini..ini + (1 << (13 - l))].fill((l, n));
    }
    v
}

pub struct Fax<O: Origen> {
    o: Bytes<O>,
    p: ParametrosFax,
    acum: u64,
    hay: u32,
    /// Bits de mentira añadidos al acabarse los datos.
    falsos: u32,
    blancos: Vec<(u8, u16)>,
    negros: Vec<(u8, u16)>,
    /// Cambios de color de la fila anterior.
    previa: Vec<usize>,
    actual: Vec<usize>,
    fila: usize,
}

impl<O: Origen> Fax<O> {
    pub fn new(o: O, p: ParametrosFax) -> Self {
        Fax {
            o: Bytes::new(o),
            p,
            acum: 0,
            hay: 0,
            falsos: 0,
            blancos: tabla(&BLANCOS),
            negros: tabla(&NEGROS),
            previa: vec![],
            actual: vec![],
            fila: 0,
        }
    }

    /// Los `n` bits siguientes, sin consumirlos.
    fn ver(&mut self, n: u32) -> Result<u32, ErrorFiltro> {
        while self.hay < n {
            let b = match self.o.uno()? {
                Some(b) => b,
                None => {
                    self.falsos += 8;
                    0
                }
            };
            self.acum = self.acum << 8 | b as u64;
            self.hay += 8;
        }
        Ok((self.acum >> (self.hay - n)) as u32 & ((1 << n) - 1))
    }

    fn quitar(&mut self, n: u32) {
        self.hay = self.hay.saturating_sub(n);
    }

    fn acabado(&self) -> bool {
        self.falsos > 0 && self.hay <= self.falsos
    }

    /// Tras la última fila: se come el fin de bloque (EOFB) si está, y dice cuántos bytes leídos sobran.
    pub(crate) fn terminar(&mut self) -> Result<usize, ErrorFiltro> {
        if self.ver(24)? == 0x00_1001 {
            self.quitar(24);
        }
        Ok((self.hay.saturating_sub(self.falsos) / 8) as usize)
    }

    /// Bytes de entrada ya leídos del origen pero no consumidos tras terminar la decodificación.
    pub fn sobrante(&mut self) -> Result<Vec<u8>, ErrorFiltro> {
        let en_acum = self.terminar()?;
        let resto = self.o.sobrante();
        let mut sal = Vec::with_capacity(en_acum + resto.len());
        for j in (0..en_acum).rev() {
            sal.push(((self.acum >> (self.falsos + (j as u32) * 8)) & 0xff) as u8);
        }
        sal.extend_from_slice(resto);
        Ok(sal)
    }

    /// Una tirada entera: composiciones y terminación. `None` si el código no existe.
    fn tirada(&mut self, negro: bool) -> Result<Option<usize>, ErrorFiltro> {
        let mut n = 0;
        loop {
            let v = self.ver(13)? as usize;
            let (l, t) = if negro { self.negros[v] } else { self.blancos[v] };
            if l == 0 {
                return Ok(None);
            }
            self.quitar(l as u32);
            n += t as usize;
            if t < 64 {
                return Ok(Some(n));
            }
            if n > self.p.columnas {
                return Ok(None);
            }
        }
    }

    /// Salta los fines de línea (EOL) que haya. Da cuántos.
    fn fines(&mut self) -> Result<usize, ErrorFiltro> {
        let mut n = 0;
        loop {
            // Relleno de ceros hasta el 1 del EOL.
            let mut ceros = 0;
            while self.ver(12)? == 0 && !self.acabado() {
                self.quitar(1);
                ceros += 1;
                if ceros > 1 << 16 {
                    return Ok(n);
                }
            }
            if self.ver(12)? != 1 {
                return Ok(n);
            }
            self.quitar(12);
            n += 1;
            if self.p.k > 0 && self.ver(13)? == 0b1_0000_0000_0001 {
                self.quitar(1); // el bit de modo entre dos EOL seguidos
            }
        }
    }

    fn fila_1d(&mut self) -> Result<bool, ErrorFiltro> {
        let mut a = 0;
        let mut negro = false;
        while a < self.p.columnas {
            let Some(n) = self.tirada(negro)? else { return Ok(false) };
            a = (a + n).min(self.p.columnas);
            self.actual.push(a);
            negro = !negro;
        }
        Ok(true)
    }

    fn fila_2d(&mut self) -> Result<bool, ErrorFiltro> {
        let w = self.p.columnas;
        let mut a0 = 0usize;
        let mut primera = true;
        let mut negro = false;
        let mut i = 0;
        while a0 < w {
            // b1: el primer cambio de la fila de arriba a la derecha de a0 y al color contrario.
            i = i.min(self.previa.len());
            while i > 0 && self.previa[i - 1] > a0 {
                i -= 1;
            }
            while i < self.previa.len() && ((self.previa[i] <= a0 && !(primera && self.previa[i] == 0)) || (i % 2 == 1) != negro)
            {
                i += 1;
            }
            let b = |k: usize| self.previa.get(i + k).copied().unwrap_or(w);
            let (b1, b2) = (b(0), b(1));
            let v = self.ver(7)?;
            let (largo, desvio) = match v {
                _ if v >> 6 == 1 => (1, 0i64),
                _ if v >> 4 == 0b011 => (3, 1),
                _ if v >> 4 == 0b010 => (3, -1),
                _ if v >> 1 == 0b000011 => (6, 2),
                _ if v >> 1 == 0b000010 => (6, -2),
                0b0000011 => (7, 3),
                0b0000010 => (7, -3),
                _ if v >> 4 == 0b001 => {
                    self.quitar(3);
                    let (Some(x), Some(y)) = (self.tirada(negro)?, self.tirada(!negro)?) else { return Ok(false) };
                    let a1 = (a0 + x).min(w);
                    let a2 = (a1 + y).min(w);
                    self.actual.extend([a1, a2]);
                    a0 = a2;
                    primera = false;
                    continue;
                }
                _ if v >> 3 == 0b0001 => {
                    self.quitar(4);
                    a0 = b2;
                    primera = false;
                    continue;
                }
                _ => return Ok(false),
            };
            self.quitar(largo);
            let a1 = (b1 as i64 + desvio).clamp(a0 as i64, w as i64) as usize;
            self.actual.push(a1);
            a0 = a1;
            primera = false;
            negro = !negro;
        }
        Ok(true)
    }
}

impl<O: Origen> Golpe for Fax<O> {
    fn golpe(&mut self, sal: &mut Vec<u8>) -> Result<bool, ErrorFiltro> {
        if self.p.filas > 0 && self.fila >= self.p.filas {
            return Ok(false);
        }
        if self.p.alinear && self.p.k < 0 {
            self.quitar(self.hay % 8);
        }
        self.actual.clear();
        let bien = if self.p.k < 0 {
            // EOFB: dos EOL.
            if self.ver(24)? == 0x00_1001 {
                return Ok(false);
            }
            !self.acabado() && self.fila_2d()?
        } else {
            let n = self.fines()?;
            if self.acabado() || n >= 6 || (n >= 2 && self.fila > 0) {
                return Ok(false);
            }
            if n == 0 && self.p.alinear {
                self.quitar(self.hay % 8);
            }
            let una = self.p.k == 0 || {
                let b = self.ver(1)? == 1;
                self.quitar(1);
                b
            };
            if una { self.fila_1d()? } else { self.fila_2d()? }
        };
        if !bien && self.actual.is_empty() {
            return Ok(false);
        }
        // Los cambios alternan blanco y negro; el primero empieza en blanco.
        let w = self.p.columnas;
        let ini = sal.len();
        sal.resize(ini + w.div_ceil(8), if self.p.negro_es_uno { 0 } else { 0xff });
        let fila = &mut sal[ini..];
        for par in self.actual.chunks(2) {
            let (a, b) = (par[0], par.get(1).copied().unwrap_or(w));
            for x in a..b.min(w) {
                fila[x / 8] ^= 0x80 >> (x % 8);
            }
        }
        std::mem::swap(&mut self.previa, &mut self.actual);
        self.fila += 1;
        Ok(bien)
    }
}
