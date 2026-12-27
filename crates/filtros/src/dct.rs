//! DCTDecode: JPEG secuencial y progresivo con Huffman (ITU T.81), de 8 bits.
//!
//! Los coeficientes de un JPEG progresivo se guardan enteros; los secuenciales se decodifican y se
//! entregan fila de bloques a fila de bloques.

use std::sync::Mutex;

use crate::{Cabecera, ErrorFiltro, Origen, Repartir, leer_todo};

/// Bytes comprimidos y píxeles que se admiten.
const TOPE_CRUDO: usize = 1 << 30;
const TOPE_PIXELES: usize = 1 << 29;

const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55,
    62, 63,
];

fn error(s: &str) -> ErrorFiltro {
    ErrorFiltro(format!("DCTDecode: {s}"))
}

const RAPIDOS: u32 = 11;

#[derive(Clone)]
struct Huffman {
    /// Para los códigos de hasta `RAPIDOS` bits: valor y longitud.
    rapida: Vec<(u8, u8)>,
    /// Atajo AC de 1 sola búsqueda: `(valor_con_signo, salto, bits_totales)`.
    /// `salto == 0`: usar camino general; `salto == 255`: EOB; `1..=16`: `run + 1`.
    rapida_ac: Vec<(i16, u8, u8)>,
    /// Por longitud: primer código que ya no es de esa longitud, y qué restarle para dar con el valor.
    tope: [i32; 18],
    resta: [i32; 17],
    valores: Vec<u8>,
}

/// Componentes de un barrido y sus parámetros (Ss, Se, Ah, Al).
type Barrido = (Vec<usize>, [usize; 4]);

impl Huffman {
    fn new(cuentas: &[u8; 16], valores: Vec<u8>) -> Huffman {
        let tam = 1usize << RAPIDOS;
        let mut h = Huffman {
            rapida: vec![(0, 0); tam],
            rapida_ac: vec![(0, 0, 0); tam],
            tope: [0; 18],
            resta: [0; 17],
            valores,
        };
        let (mut codigo, mut k) = (0i32, 0i32);
        for l in 1..=16usize {
            h.resta[l] = codigo - k;
            for _ in 0..cuentas[l - 1] {
                if l as u32 <= RAPIDOS {
                    let ini = (codigo as usize) << (RAPIDOS as usize - l);
                    let v = h.valores.get(k as usize).copied().unwrap_or(0);
                    let fin = (ini + (1 << (RAPIDOS as usize - l))).min(tam);
                    if ini < fin {
                        h.rapida[ini..fin].fill((v, l as u8));
                    }
                }
                codigo += 1;
                k += 1;
            }
            h.tope[l] = codigo << (16 - l);
            codigo <<= 1;
        }
        h.tope[17] = i32::MAX;
        for (idx, &(rs, l)) in h.rapida.iter().enumerate() {
            if l == 0 {
                continue;
            }
            let r = rs >> 4;
            let s = rs & 15;
            if s == 0 {
                if r == 0 {
                    h.rapida_ac[idx] = (0, 255, l);
                }
            } else if (l as u32) + (s as u32) <= RAPIDOS {
                let shift = RAPIDOS as usize - l as usize - s as usize;
                let raw = ((idx >> shift) & ((1usize << s) - 1)) as i32;
                let val = if raw < (1 << (s - 1)) { raw - (1 << s) + 1 } else { raw } as i16;
                h.rapida_ac[idx] = (val, r + 1, l + s);
            }
        }
        h
    }
}

/// Lector de bits de los datos comprimidos, que quita los ceros de relleno tras 0xFF.
struct Bits {
    acum: u64,
    hay: u32,
    /// Se ha llegado a un marcador: a partir de ahí todo son ceros.
    marcador: bool,
}

impl Bits {
    #[inline]
    fn llenar(&mut self, d: &[u8], pos: &mut usize) {
        if !self.marcador && self.hay <= 56 && *pos + 8 <= d.len() {
            let p = *pos;
            let w = u64::from_be_bytes([d[p], d[p + 1], d[p + 2], d[p + 3], d[p + 4], d[p + 5], d[p + 6], d[p + 7]]);
            // Si ningún byte es 0xFF, entran todos de golpe sin comprobar rellenos.
            if (!w).wrapping_sub(0x0101_0101_0101_0101) & w & 0x8080_8080_8080_8080 == 0 {
                let bytes = ((64 - self.hay) >> 3) as usize;
                if bytes == 8 {
                    self.acum = w;
                } else {
                    let shift = 64 - bytes * 8;
                    self.acum |= (w >> shift) << (shift - self.hay as usize);
                }
                self.hay += (bytes * 8) as u32;
                *pos = p + bytes;
                return;
            }
        }
        self.llenar_lento(d, pos);
    }

    #[cold]
    fn llenar_lento(&mut self, d: &[u8], pos: &mut usize) {
        while self.hay <= 56 {
            let mut b = 0;
            if !self.marcador {
                match d.get(*pos) {
                    Some(0xff) => {
                        if d.get(*pos + 1) == Some(&0) {
                            b = 0xff;
                            *pos += 2;
                        } else {
                            self.marcador = true;
                        }
                    }
                    Some(&x) => {
                        b = x;
                        *pos += 1;
                    }
                    None => self.marcador = true,
                }
            }
            self.acum |= (b as u64) << (56 - self.hay);
            self.hay += 8;
        }
    }
    #[inline]
    fn bits(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        let v = (self.acum >> (64 - n)) as i32;
        self.acum <<= n;
        self.hay -= n;
        v
    }
    /// Un valor con signo de `n` bits (T.81, F.2.2.1), sin ramas, para `n` en `1..=15`.
    #[inline(always)]
    fn con_signo_nz(&mut self, n: u32) -> i32 {
        let v = (self.acum >> (64 - n)) as i32;
        let masc = !((self.acum as i64) >> 63) as i32;
        self.acum <<= n;
        self.hay -= n;
        v + (masc & (-(1i32 << n) + 1))
    }
    /// Un valor con signo de n bits (T.81, F.2.2.1).
    #[inline]
    fn con_signo(&mut self, n: u32) -> i32 {
        if n == 0 { 0 } else { self.con_signo_nz(n) }
    }
}

struct Lector<'a> {
    d: &'a [u8],
    pos: usize,
    b: Bits,
}

impl Lector<'_> {
    #[inline]
    fn simbolo(&mut self, h: &Huffman) -> u8 {
        if self.b.hay < 32 {
            self.b.llenar(self.d, &mut self.pos);
        }
        let (v, l) = h.rapida[(self.b.acum >> (64 - RAPIDOS)) as usize];
        if l > 0 {
            self.b.acum <<= l;
            self.b.hay -= l as u32;
            return v;
        }
        let c = (self.b.acum >> 48) as i32;
        let mut l = RAPIDOS as usize + 1;
        while l <= 16 && c >= h.tope[l] {
            l += 1;
        }
        let l = l.min(16);
        let v = h.valores.get(((c >> (16 - l)) - h.resta[l]).max(0) as usize).copied().unwrap_or(0);
        self.b.acum <<= l;
        self.b.hay -= l as u32;
        v
    }
    #[inline]
    fn recibir(&mut self, n: u32) -> i32 {
        if self.b.hay < 32 {
            self.b.llenar(self.d, &mut self.pos);
        }
        self.b.con_signo(n)
    }
    #[inline]
    fn bit(&mut self) -> i32 {
        if self.b.hay < 32 {
            self.b.llenar(self.d, &mut self.pos);
        }
        self.b.bits(1)
    }
}

#[derive(Clone, Default)]
struct Comp {
    id: u8,
    h: usize,
    v: usize,
    tq: usize,
    /// Bloques por fila y por columna, con el relleno de los MCU.
    bw: usize,
    bh: usize,
    /// Bloques que de verdad tiene, para los barridos de un solo componente.
    rw: usize,
    rh: usize,
    coef: Vec<i16>,
    td: usize,
    ta: usize,
    pred: i32,
}

struct Jpeg {
    d: Vec<u8>,
    pos: usize,
    ancho: usize,
    alto: usize,
    progresivo: bool,
    comps: Vec<Comp>,
    q: [[f32; 64]; 4],
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
    reinicio: usize,
    adobe: Option<u8>,
    hmax: usize,
    vmax: usize,
}

impl Jpeg {
    fn u16(&self, p: usize) -> usize {
        (self.d.get(p).copied().unwrap_or(0) as usize) << 8 | self.d.get(p + 1).copied().unwrap_or(0) as usize
    }

    /// Busca el marcador siguiente.
    fn marcador(&mut self) -> Option<u8> {
        loop {
            while *self.d.get(self.pos)? != 0xff {
                self.pos += 1;
            }
            while *self.d.get(self.pos)? == 0xff {
                self.pos += 1;
            }
            let m = self.d[self.pos];
            self.pos += 1;
            if m != 0 {
                return Some(m);
            }
        }
    }

    /// Lee segmentos hasta el siguiente barrido, y da sus componentes y parámetros.
    fn hasta_barrido(&mut self) -> Result<Option<Barrido>, ErrorFiltro> {
        while let Some(m) = self.marcador() {
            if matches!(m, 0xd8 | 0x01 | 0xd0..=0xd7) {
                continue;
            }
            if m == 0xd9 {
                return Ok(None);
            }
            let ini = self.pos + 2;
            let fin = (self.pos + self.u16(self.pos).max(2)).min(self.d.len());
            if ini > fin {
                return Ok(None);
            }
            self.pos = fin;
            let s = self.d[ini..fin].to_vec();
            match m {
                0xdb => self.cuantizacion(&s),
                0xc4 => self.huffman(&s),
                0xc0..=0xc2 => self.marco(&s, m == 0xc2)?,
                0xc3 | 0xc5..=0xcf => return Err(error("clase de JPEG sin implementar")),
                0xdd => self.reinicio = s.first_chunk::<2>().map_or(0, |b| u16::from_be_bytes(*b) as usize),
                0xee if s.starts_with(b"Adobe") => self.adobe = s.get(11).copied(),
                0xda => {
                    let n = s.first().copied().unwrap_or(0) as usize;
                    if self.comps.is_empty() || n == 0 || s.len() < 4 + 2 * n {
                        return Err(error("barrido sin cabecera"));
                    }
                    let mut v = Vec::new();
                    for k in 0..n {
                        let (id, t) = (s[1 + 2 * k], s[2 + 2 * k]);
                        let Some(i) = self.comps.iter().position(|c| c.id == id) else { continue };
                        self.comps[i].td = (t >> 4) as usize & 3;
                        self.comps[i].ta = t as usize & 3;
                        v.push(i);
                    }
                    let r = &s[1 + 2 * n..];
                    let par = [r[0] as usize, (r[1] as usize).min(63), (r[2] >> 4) as usize, (r[2] & 15) as usize];
                    return Ok(Some((v, par)));
                }
                _ => {}
            }
        }
        Ok(None)
    }

    fn cuantizacion(&mut self, mut s: &[u8]) {
        while let Some((&t, r)) = s.split_first() {
            let (ancha, i) = (t >> 4 != 0, t as usize & 3);
            let n = if ancha { 128 } else { 64 };
            if r.len() < n {
                return;
            }
            for k in 0..64 {
                let v = if ancha { u16::from_be_bytes([r[2 * k], r[2 * k + 1]]) } else { r[k] as u16 };
                self.q[i][ZIGZAG[k] as usize] = v as f32;
            }
            s = &r[n..];
        }
    }

    fn huffman(&mut self, mut s: &[u8]) {
        while let Some((&t, r)) = s.split_first() {
            let Some(c) = r.first_chunk::<16>() else { return };
            let n: usize = c.iter().map(|&v| v as usize).sum();
            if r.len() < 16 + n {
                return;
            }
            let h = Huffman::new(c, r[16..16 + n].to_vec());
            let i = t as usize & 3;
            if t >> 4 == 0 { self.dc[i] = Some(h) } else { self.ac[i] = Some(h) }
            s = &r[16 + n..];
        }
    }

    fn marco(&mut self, s: &[u8], progresivo: bool) -> Result<(), ErrorFiltro> {
        if s.len() < 6 || s[0] != 8 || !self.comps.is_empty() {
            return Err(error("cabecera no válida"));
        }
        self.progresivo = progresivo;
        self.alto = u16::from_be_bytes([s[1], s[2]]) as usize;
        self.ancho = u16::from_be_bytes([s[3], s[4]]) as usize;
        let n = s[5] as usize;
        if self.ancho == 0 || self.alto == 0 || !(1..=4).contains(&n) || s.len() < 6 + 3 * n {
            return Err(error("tamaño no válido"));
        }
        if self.ancho * self.alto > TOPE_PIXELES {
            return Err(error("imagen demasiado grande"));
        }
        for k in 0..n {
            let c = &s[6 + 3 * k..];
            let (h, v) = ((c[1] >> 4) as usize, (c[1] & 15) as usize);
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                return Err(error("submuestreo no válido"));
            }
            self.comps.push(Comp { id: c[0], h, v, tq: c[2] as usize & 3, ..Comp::default() });
        }
        // Con un solo componente los bloques van sueltos, fila a fila, declare el submuestreo que declare (A.2.2).
        // Muchos JPEG en gris dicen 2×2.
        if let [c] = &mut self.comps[..] {
            (c.h, c.v) = (1, 1);
        }
        self.hmax = self.comps.iter().map(|c| c.h).max().unwrap_or(1);
        self.vmax = self.comps.iter().map(|c| c.v).max().unwrap_or(1);
        let (mw, mh) = (self.ancho.div_ceil(8 * self.hmax), self.alto.div_ceil(8 * self.vmax));
        for c in &mut self.comps {
            c.bw = mw * c.h;
            c.bh = mh * c.v;
            c.rw = (self.ancho * c.h).div_ceil(self.hmax).div_ceil(8);
            c.rh = (self.alto * c.v).div_ceil(self.vmax).div_ceil(8);
            // Un secuencial solo necesita una fila de MCU a la vez.
            let filas = if progresivo { c.bh } else { c.v };
            let n = c.bw * filas * 64;
            c.coef.try_reserve_exact(n).map_err(|_| error("sin memoria"))?;
            c.coef.resize(n, 0);
        }
        Ok(())
    }

    /// Empieza a leer bits tras una cabecera de barrido o un reinicio.
    fn reiniciar(comps: &mut [Comp], l: &mut Lector) {
        l.b = Bits { acum: 0, hay: 0, marcador: false };
        comps.iter_mut().for_each(|c| c.pred = 0);
    }

    /// Salta al marcador RST que toca, si está.
    fn saltar_rst(l: &mut Lector) {
        let mut p = l.pos;
        while p + 1 < l.d.len() {
            if l.d[p] == 0xff && l.d[p + 1] != 0 && l.d[p + 1] != 0xff {
                if (0xd0..=0xd7).contains(&l.d[p + 1]) {
                    l.pos = p + 2;
                }
                return;
            }
            p += 1;
        }
    }

    /// Un barrido entero de un progresivo.
    fn barrido(&mut self, cuales: &[usize], [ss, se, ah, al]: [usize; 4]) {
        let d = std::mem::take(&mut self.d);
        let mut l = Lector { d: &d, pos: self.pos, b: Bits { acum: 0, hay: 0, marcador: false } };
        Self::reiniciar(&mut self.comps, &mut l);
        let mut eob = 0u32;
        let uno = cuales.len() == 1;
        let (mw, mh) = if uno {
            (self.comps[cuales[0]].rw, self.comps[cuales[0]].rh)
        } else {
            (self.ancho.div_ceil(8 * self.hmax), self.alto.div_ceil(8 * self.vmax))
        };
        let vacia = Huffman::new(&[0; 16], vec![]);
        'todo: for m in 0..mw * mh {
            if self.reinicio > 0 && m > 0 && m % self.reinicio == 0 {
                Self::saltar_rst(&mut l);
                Self::reiniciar(&mut self.comps, &mut l);
                eob = 0;
            }
            if l.b.marcador && l.b.acum == 0 && l.pos >= d.len() {
                break 'todo;
            }
            for &ci in cuales {
                let (dc, ac) = {
                    let c = &self.comps[ci];
                    (self.dc[c.td].as_ref().unwrap_or(&vacia), self.ac[c.ta].as_ref().unwrap_or(&vacia))
                };
                let c = &mut self.comps[ci];
                let (h, v) = if uno { (1, 1) } else { (c.h, c.v) };
                for by in 0..v {
                    for bx in 0..h {
                        let (x, y) = (m % mw * h + bx, m / mw * v + by);
                        let i = (y * c.bw + x) * 64;
                        let Some(b) = c.coef.get_mut(i..i + 64) else { continue };
                        if ss == 0 {
                            if ah == 0 {
                                let t = l.simbolo(dc).min(15);
                                c.pred = c.pred.wrapping_add(l.recibir(t as u32));
                                b[0] = (c.pred << al) as i16;
                            } else if l.bit() != 0 {
                                b[0] |= 1 << al;
                            }
                        } else if ah == 0 {
                            primera(&mut l, ac, b, ss, se, al, &mut eob);
                        } else {
                            refinar(&mut l, ac, b, ss, se, al, &mut eob);
                        }
                    }
                }
            }
        }
        self.pos = l.pos;
        self.d = d;
    }
}

fn primera(l: &mut Lector, ac: &Huffman, b: &mut [i16], ss: usize, se: usize, al: usize, eob: &mut u32) {
    if *eob > 0 {
        *eob -= 1;
        return;
    }
    let mut k = ss;
    while k <= se {
        let rs = l.simbolo(ac);
        let (r, s) = ((rs >> 4) as usize, (rs & 15) as u32);
        if s == 0 {
            if r < 15 {
                *eob = (1 << r) - 1;
                if r > 0 {
                    l.b.llenar(l.d, &mut l.pos);
                    *eob += l.b.bits(r as u32) as u32;
                }
                return;
            }
            k += 16;
        } else {
            k += r;
            if k > 63 {
                return;
            }
            b[ZIGZAG[k] as usize] = (l.recibir(s) << al) as i16;
            k += 1;
        }
    }
}

fn refinar(l: &mut Lector, ac: &Huffman, b: &mut [i16], ss: usize, se: usize, al: usize, eob: &mut u32) {
    let uno = 1i16 << al;
    let corregir = |l: &mut Lector, v: &mut i16| {
        if l.bit() != 0 && *v & uno == 0 {
            *v += if *v >= 0 { uno } else { -uno };
        }
    };
    let mut k = ss;
    if *eob == 0 {
        while k <= se {
            let rs = l.simbolo(ac);
            let (mut r, s) = ((rs >> 4) as i32, rs & 15);
            let mut nuevo = 0;
            if s == 0 {
                if r < 15 {
                    *eob = 1 << r;
                    if r > 0 {
                        l.b.llenar(l.d, &mut l.pos);
                        *eob += l.b.bits(r as u32) as u32;
                    }
                    break;
                }
            } else {
                nuevo = if l.bit() != 0 { uno } else { -uno };
            }
            while k <= se {
                let v = &mut b[ZIGZAG[k] as usize];
                k += 1;
                if *v != 0 {
                    corregir(l, v);
                } else {
                    if r == 0 {
                        *v = nuevo;
                        break;
                    }
                    r -= 1;
                }
            }
        }
    }
    if *eob > 0 {
        while k <= se {
            let v = &mut b[ZIGZAG[k] as usize];
            if *v != 0 {
                corregir(l, v);
            }
            k += 1;
        }
        *eob -= 1;
    }
}

/// Un bloque secuencial.
fn bloque(l: &mut Lector, dc: &Huffman, ac: &Huffman, b: &mut [i16; 64], pred: &mut i32) {
    *b = [0; 64];
    let t = l.simbolo(dc).min(15);
    // Tras `simbolo`, siempre quedan al menos 16 bits en `l.b` (>= t <= 15).
    if t > 0 {
        *pred = pred.wrapping_add(l.b.con_signo_nz(t as u32));
    }
    b[0] = *pred as i16;
    let mut k = 1usize;
    let rapida_ac = &ac.rapida_ac;
    while k < 64 {
        if l.b.hay < 16 {
            l.b.llenar(l.d, &mut l.pos);
        }
        let (val, salto, bits) = rapida_ac[(l.b.acum >> (64 - RAPIDOS)) as usize];
        if salto > 0 {
            l.b.acum <<= bits;
            l.b.hay -= bits as u32;
            if salto == 255 {
                break;
            }
            k += salto as usize;
            if k > 64 {
                break;
            }
            b[(ZIGZAG[k - 1] & 63) as usize] = val;
            continue;
        }
        let rs = l.simbolo(ac);
        let s = (rs & 15) as u32;
        let r = (rs >> 4) as usize;
        if s == 0 {
            if r != 15 {
                break;
            }
            k += 16;
            continue;
        }
        k += r;
        if k > 63 {
            break;
        }
        b[(ZIGZAG[k] & 63) as usize] = l.b.con_signo_nz(s) as i16;
        k += 1;
    }
}

/// Un bloque secuencial cuando solo se necesita el coeficiente DC (reducción 1/8).
fn bloque_dc(l: &mut Lector, dc: &Huffman, ac: &Huffman, b: &mut [i16; 64], pred: &mut i32) {
    let t = l.simbolo(dc).min(15);
    if t > 0 {
        *pred = pred.wrapping_add(l.b.con_signo_nz(t as u32));
    }
    b[0] = *pred as i16;
    let mut k = 1usize;
    let rapida_ac = &ac.rapida_ac;
    while k < 64 {
        if l.b.hay < 16 {
            l.b.llenar(l.d, &mut l.pos);
        }
        let (_, salto, bits) = rapida_ac[(l.b.acum >> (64 - RAPIDOS)) as usize];
        if salto > 0 {
            l.b.acum <<= bits;
            l.b.hay -= bits as u32;
            if salto == 255 {
                break;
            }
            k += salto as usize;
            continue;
        }
        let rs = l.simbolo(ac);
        let s = (rs & 15) as u32;
        let r = (rs >> 4) as usize;
        if s == 0 {
            if r != 15 {
                break;
            }
            k += 16;
            continue;
        }
        k += r + 1;
        if k > 64 {
            break;
        }
        l.b.acum <<= s;
        l.b.hay -= s;
    }
}

/// Transformada inversa de un bloque 8×8 sin trasponer: la pasada de columnas opera las 8 columnas
/// en paralelo (vectorizable en AVX2 y NEON) y escribe filas contiguas en `sal`.
fn muestras_8(b: &[i16], q: &[f32; 64], sal: &mut [u8], paso: usize) {
    const C: [f32; 8] =
        [0.353_553_4, 0.490_392_64, 0.461_939_77, 0.415_734_8, 0.353_553_4, 0.277_785_12, 0.191_341_72, 0.097_545_16];
    if b[1..].iter().all(|&v| v == 0) {
        let v = (b[0] as f32 * q[0] * 0.125 + 128.5).clamp(0.0, 255.0) as u8;
        (0..8).for_each(|y| sal[y * paso..][..8].fill(v));
        return;
    }
    // Pasada 1: por filas, escribiendo `t[fila][col]` en orden natural.
    let mut t = [[0.0f32; 8]; 8];
    let mut ult_fila = 0usize;
    for (f, fila) in t.iter_mut().enumerate() {
        let off = 8 * f;
        if b[off + 1..off + 8] == [0; 7] {
            if b[off] == 0 {
                continue;
            }
            let dc = C[4] * (b[off] as f32 * q[off]);
            *fila = [dc; 8];
            ult_fila = f;
            continue;
        }
        ult_fila = f;
        let x0 = b[off] as f32 * q[off];
        let x1 = b[off + 1] as f32 * q[off + 1];
        let x2 = b[off + 2] as f32 * q[off + 2];
        let x3 = b[off + 3] as f32 * q[off + 3];
        if b[off + 4..off + 8] == [0; 4] {
            let a = C[4] * x0;
            let (c, d) = (C[2] * x2, C[6] * x2);
            let e = [a + c, a + d, a - d, a - c];
            let o = [
                C[1] * x1 + C[3] * x3,
                C[3] * x1 - C[7] * x3,
                C[5] * x1 - C[1] * x3,
                C[7] * x1 - C[5] * x3,
            ];
            *fila = [
                e[0] + o[0], e[1] + o[1], e[2] + o[2], e[3] + o[3],
                e[3] - o[3], e[2] - o[2], e[1] - o[1], e[0] - o[0],
            ];
            continue;
        }
        let x4 = b[off + 4] as f32 * q[off + 4];
        let x5 = b[off + 5] as f32 * q[off + 5];
        let x6 = b[off + 6] as f32 * q[off + 6];
        let x7 = b[off + 7] as f32 * q[off + 7];
        let (a, b4) = (C[4] * (x0 + x4), C[4] * (x0 - x4));
        let (c, d) = (C[2] * x2 + C[6] * x6, C[6] * x2 - C[2] * x6);
        let e = [a + c, b4 + d, b4 - d, a - c];
        let o = [
            C[1] * x1 + C[3] * x3 + C[5] * x5 + C[7] * x7,
            C[3] * x1 - C[7] * x3 - C[1] * x5 - C[5] * x7,
            C[5] * x1 - C[1] * x3 + C[7] * x5 + C[3] * x7,
            C[7] * x1 - C[5] * x3 + C[3] * x5 - C[1] * x7,
        ];
        *fila = [
            e[0] + o[0], e[1] + o[1], e[2] + o[2], e[3] + o[3],
            e[3] - o[3], e[2] - o[2], e[1] - o[1], e[0] - o[0],
        ];
    }
    // Pasada 2: 8 columnas a la vez, escribiendo 8 bytes contiguos por fila de salida.
    let (r0, r1, r2, r3) = (t[0], t[1], t[2], t[3]);
    let mut e = [[0.0f32; 8]; 4];
    let mut o = [[0.0f32; 8]; 4];
    if ult_fila < 4 {
        for col in 0..8 {
            let a = C[4] * r0[col];
            let (c, d) = (C[2] * r2[col], C[6] * r2[col]);
            e[0][col] = a + c;
            e[1][col] = a + d;
            e[2][col] = a - d;
            e[3][col] = a - c;
            let (x1, x3) = (r1[col], r3[col]);
            o[0][col] = C[1] * x1 + C[3] * x3;
            o[1][col] = C[3] * x1 - C[7] * x3;
            o[2][col] = C[5] * x1 - C[1] * x3;
            o[3][col] = C[7] * x1 - C[5] * x3;
        }
    } else {
        let (r4, r5, r6, r7) = (t[4], t[5], t[6], t[7]);
        for col in 0..8 {
            let (a, b4) = (C[4] * (r0[col] + r4[col]), C[4] * (r0[col] - r4[col]));
            let (c, d) = (C[2] * r2[col] + C[6] * r6[col], C[6] * r2[col] - C[2] * r6[col]);
            e[0][col] = a + c;
            e[1][col] = b4 + d;
            e[2][col] = b4 - d;
            e[3][col] = a - c;
            let (x1, x3, x5, x7) = (r1[col], r3[col], r5[col], r7[col]);
            o[0][col] = C[1] * x1 + C[3] * x3 + C[5] * x5 + C[7] * x7;
            o[1][col] = C[3] * x1 - C[7] * x3 - C[1] * x5 - C[5] * x7;
            o[2][col] = C[5] * x1 - C[1] * x3 + C[7] * x5 + C[3] * x7;
            o[3][col] = C[7] * x1 - C[5] * x3 + C[3] * x5 - C[1] * x7;
        }
    }
    for k in 0..4 {
        let f_sup = &mut sal[k * paso..][..8];
        for col in 0..8 {
            f_sup[col] = (e[k][col] + o[k][col] + 128.5).clamp(0.0, 255.0) as u8;
        }
        let f_inf = &mut sal[(7 - k) * paso..][..8];
        for col in 0..8 {
            f_inf[col] = (e[k][col] - o[k][col] + 128.5).clamp(0.0, 255.0) as u8;
        }
    }
}

/// Media exacta de cada 2×2 del bloque 8×8 (reducción 1/2: salida 4×4), sin trasponer.
fn muestras_4(b: &[i16], q: &[f32; 64], sal: &mut [u8], paso: usize) {
    const C0: f32 = 0.353_553_4;
    const E2: f32 = 0.326_640_74;
    const E6: f32 = 0.135_299_03;
    const A1: f32 = 0.453_063_72;
    const A3: f32 = 0.159_094_82;
    const A5: f32 = -0.106_303_76;
    const A7: f32 = -0.090_119_98;
    const B1: f32 = 0.187_665_14;
    const B3: f32 = -0.384_088_88;
    const B5: f32 = 0.256_64;
    const B7: f32 = -0.037_328_92;
    if b[1..] == [0; 63] {
        // Mantener los dos redondeos de la transformada, incluso en los empates.
        let dc = C0 * (b[0] as f32 * q[0]);
        let v = (C0 * dc + 128.5).clamp(0.0, 255.0) as u8;
        for y in 0..4 {
            sal[y * paso..][..4].fill(v);
        }
        return;
    }
    let mut t = [[0.0f32; 4]; 8];
    for f in [0, 1, 2, 3, 5, 6, 7] {
        let off = 8 * f;
        if b[off + 1..off + 8] == [0; 7] {
            if b[off] == 0 {
                continue;
            }
            let dc = C0 * (b[off] as f32 * q[off]);
            t[f] = [dc; 4];
            continue;
        }
        let x0 = b[off] as f32 * q[off];
        let x1 = b[off + 1] as f32 * q[off + 1];
        let x2 = b[off + 2] as f32 * q[off + 2];
        let x3 = b[off + 3] as f32 * q[off + 3];
        let x5 = b[off + 5] as f32 * q[off + 5];
        let x6 = b[off + 6] as f32 * q[off + 6];
        let x7 = b[off + 7] as f32 * q[off + 7];
        let dc = C0 * x0;
        let p = E2 * x2 - E6 * x6;
        let (e0, e1) = (dc + p, dc - p);
        let o0 = A1 * x1 + A3 * x3 + A5 * x5 + A7 * x7;
        let o1 = B1 * x1 + B3 * x3 + B5 * x5 + B7 * x7;
        t[f] = [e0 + o0, e1 + o1, e1 - o1, e0 - o0];
    }
    let mut e0 = [0.0f32; 4];
    let mut e1 = [0.0f32; 4];
    let mut o0 = [0.0f32; 4];
    let mut o1 = [0.0f32; 4];
    for col in 0..4 {
        let dc = C0 * t[0][col];
        let p = E2 * t[2][col] - E6 * t[6][col];
        e0[col] = dc + p;
        e1[col] = dc - p;
        o0[col] = A1 * t[1][col] + A3 * t[3][col] + A5 * t[5][col] + A7 * t[7][col];
        o1[col] = B1 * t[1][col] + B3 * t[3][col] + B5 * t[5][col] + B7 * t[7][col];
    }
    for col in 0..4 {
        sal[col] = (e0[col] + o0[col] + 128.5).clamp(0.0, 255.0) as u8;
    }
    for col in 0..4 {
        sal[paso + col] = (e1[col] + o1[col] + 128.5).clamp(0.0, 255.0) as u8;
    }
    for col in 0..4 {
        sal[2 * paso + col] = (e1[col] - o1[col] + 128.5).clamp(0.0, 255.0) as u8;
    }
    for col in 0..4 {
        sal[3 * paso + col] = (e0[col] - o0[col] + 128.5).clamp(0.0, 255.0) as u8;
    }
}

/// Media exacta de cada 4×4 del bloque 8×8 (reducción 1/4: salida 2×2).
fn muestras_2(b: &[i16], q: &[f32; 64], sal: &mut [u8], paso: usize) {
    const C0: f32 = 0.353_553_4;
    const K1: f32 = 0.320_364_43;
    const K3: f32 = -0.112_497_03;
    const K5: f32 = 0.075_168_11;
    const K7: f32 = -0.063_724_45;
    if b[1..] == [0; 63] {
        // Mantener los dos redondeos de la transformada, incluso en los empates.
        let dc = C0 * (b[0] as f32 * q[0]);
        let v = (C0 * dc + 128.5).clamp(0.0, 255.0) as u8;
        for y in 0..2 {
            sal[y * paso..][..2].fill(v);
        }
        return;
    }
    let mut t = [[0.0f32; 8]; 2];
    for f in [0, 1, 3, 5, 7] {
        let off = 8 * f;
        let e = C0 * (b[off] as f32 * q[off]);
        let o = K1 * (b[off + 1] as f32 * q[off + 1])
            + K3 * (b[off + 3] as f32 * q[off + 3])
            + K5 * (b[off + 5] as f32 * q[off + 5])
            + K7 * (b[off + 7] as f32 * q[off + 7]);
        t[0][f] = e + o;
        t[1][f] = e - o;
    }
    for (col, x) in t.iter().enumerate() {
        let e = C0 * x[0];
        let o = K1 * x[1] + K3 * x[3] + K5 * x[5] + K7 * x[7];
        sal[col] = (e + o + 128.5).clamp(0.0, 255.0) as u8;
        sal[paso + col] = (e - o + 128.5).clamp(0.0, 255.0) as u8;
    }
}

/// Media exacta del bloque 8×8 entero (reducción 1/8: salida 1×1).
#[inline]
fn muestras_1(b: &[i16], q: &[f32; 64], sal: &mut [u8]) {
    sal[0] = (b[0] as f32 * q[0] * 0.125 + 128.5).clamp(0.0, 255.0) as u8;
}

/// Descuantiza y transforma un bloque a muestras de 8 bits según `reduccion` (0..=3).
fn muestras(b: &[i16], q: &[f32; 64], sal: &mut [u8], paso: usize, reduccion: u32) {
    match reduccion {
        0 => muestras_8(b, q, sal, paso),
        1 => muestras_4(b, q, sal, paso),
        2 => muestras_2(b, q, sal, paso),
        _ => muestras_1(b, q, sal),
    }
}

/// Tamaño y componentes de un JPEG, mirando solo su cabecera.
pub fn cabecera_jpeg(d: &[u8]) -> Option<Cabecera> {
    let mut p = 2;
    while p + 9 < d.len() {
        if d[p] != 0xff {
            p += 1;
            continue;
        }
        match d[p + 1] {
            0xff => p += 1,
            0x01 | 0xd0..=0xd8 => p += 2,
            0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                let u16_en = |i: usize| u16::from_be_bytes([d[i], d[i + 1]]) as usize;
                let n = d[p + 9] as usize;
                let (ancho, alto) = (u16_en(p + 7), u16_en(p + 5));
                return Some(Cabecera { ancho, alto, canales: n, todos: n, jpx: false, niveles: 3 });
            }
            _ => p += 2 + u16::from_be_bytes([d[p + 2], d[p + 3]]) as usize,
        }
    }
    None
}

/// Presupuesto máximo de coeficientes `i16` para una tira paralela de baseline sin DRI.
const PRESUPUESTO_COEF_TIRA: usize = 4 << 20;
/// Presupuesto máximo de píxeles de salida `u8` para una tira paralela de baseline sin DRI.
const PRESUPUESTO_SAL_TIRA: usize = 8 << 20;

fn reservar_ceros(n: usize) -> Option<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n).ok()?;
    v.resize(n, 0);
    Some(v)
}

/// Decodifica un JPEG: filas de componentes de 8 bits entrelazados.
pub struct Dct<O: Origen> {
    origen: Option<O>,
    /// `/ColorTransform` de los parámetros.
    transforma: Option<i64>,
    /// Veces que se reduce a la mitad por cada eje (0..=3: salida de 8, 4, 2 o 1 muestra por bloque).
    reduccion: u32,
    repartir: Option<Repartir>,
    j: Option<Jpeg>,
    sal: Vec<u8>,
    pos: usize,
    /// Siguiente fila de MCU.
    fila: usize,
    /// Filas de MCU que se decodifican por tira (> 1 para repartir IDCT y color en baseline sin DRI).
    filas_tira: usize,
    bits: Bits,
    en_reinicio: usize,
    vacia: Huffman,
    planos: Vec<(Vec<u8>, usize)>,
}

impl<O: Origen> Dct<O> {
    pub fn new(origen: O, transforma: Option<i64>) -> Self {
        Self::con_reparto(origen, transforma, 0, None)
    }

    pub fn con_reduccion(origen: O, transforma: Option<i64>, reduccion: u32) -> Self {
        Self::con_reparto(origen, transforma, reduccion, None)
    }

    pub fn con_reparto(origen: O, transforma: Option<i64>, reduccion: u32, repartir: Option<Repartir>) -> Self {
        Dct {
            origen: Some(origen),
            transforma,
            reduccion: reduccion.min(3),
            repartir,
            j: None,
            sal: vec![],
            pos: 0,
            fila: 0,
            filas_tira: 1,
            bits: Bits { acum: 0, hay: 0, marcador: false },
            en_reinicio: 0,
            vacia: Huffman::new(&[0; 16], vec![]),
            planos: vec![],
        }
    }

    fn abrir(&mut self, mut o: O) -> Result<(), ErrorFiltro> {
        let d = leer_todo(&mut o, TOPE_CRUDO)?;
        const NO: Option<Huffman> = None;
        let mut j = Jpeg {
            d,
            pos: 0,
            ancho: 0,
            alto: 0,
            progresivo: false,
            comps: vec![],
            q: [[1.0; 64]; 4],
            dc: [NO; 4],
            ac: [NO; 4],
            reinicio: 0,
            adobe: None,
            hmax: 1,
            vmax: 1,
        };
        let Some((mut v, mut par)) = j.hasta_barrido()? else { return Err(error("no hay imagen")) };
        // Un secuencial con un barrido por componente se trata como un progresivo de una pasada.
        if !j.progresivo && v.len() < j.comps.len() {
            for c in &mut j.comps {
                c.coef.resize(c.bw * c.bh * 64, 0);
            }
            j.progresivo = true;
            loop {
                j.barrido_secuencial(&v);
                match j.hasta_barrido() {
                    Ok(Some((w, _))) => v = w,
                    _ => break,
                }
            }
        } else if j.progresivo {
            loop {
                j.barrido(&v, par);
                match j.hasta_barrido() {
                    Ok(Some(s)) => (v, par) = s,
                    _ => break,
                }
            }
        }
        if let Some(rep) = self.repartir.clone() {
            if self.decodificar_en_paralelo(&j, &rep) {
                self.j = None;
                return Ok(());
            }
            if !j.progresivo {
                self.preparar_tiras(&mut j);
            }
        }
        self.j = Some(j);
        Ok(())
    }

    /// Para baseline sin DRI alineado, prepara tiras de `K` filas de MCU acotadas en memoria
    /// para leer Huffman en secuencia y repartir IDCT + color en paralelo.
    fn preparar_tiras(&mut self, j: &mut Jpeg) {
        let n = j.comps.len();
        if n == 0 {
            return;
        }
        let red = self.reduccion;
        let lado = 8usize >> red;
        let (mw, mh) = (j.ancho.div_ceil(8 * j.hmax), j.alto.div_ceil(8 * j.vmax));
        let pixeles = j.ancho.saturating_mul(j.alto);
        let ancho_sal = j.ancho.div_ceil(1 << red);
        let alto_sal = j.alto.div_ceil(1 << red);
        if (pixeles < 131_072 && mw.saturating_mul(mh) < 1024)
            || mh < 4
            || ancho_sal.saturating_mul(alto_sal) < 32_768
        {
            return;
        }
        let fila_px = lado * j.vmax;
        let paso_px = ancho_sal.saturating_mul(n);
        let bytes_coef_fila = j.comps.iter().fold(0usize, |acc, c| {
            acc.saturating_add(c.v.saturating_mul(c.bw).saturating_mul(64 * 2))
        });
        let bytes_sal_fila = fila_px.saturating_mul(paso_px);
        if bytes_coef_fila == 0 || bytes_sal_fila == 0 {
            return;
        }
        let k_coef = PRESUPUESTO_COEF_TIRA / bytes_coef_fila;
        let k_sal = PRESUPUESTO_SAL_TIRA / bytes_sal_fila;
        let k = k_coef.min(k_sal).clamp(1, mh);
        if k < 4 {
            return;
        }
        let mut tamanos = Vec::with_capacity(n);
        for c in &j.comps {
            let Some(tam) = c.bw.checked_mul(c.v).and_then(|v| v.checked_mul(k)).and_then(|v| v.checked_mul(64)) else {
                return;
            };
            tamanos.push(tam);
        }
        for (c, &tam) in j.comps.iter_mut().zip(&tamanos) {
            let extra = tam.saturating_sub(c.coef.len());
            if c.coef.try_reserve_exact(extra).is_err() {
                return;
            }
        }
        for (c, &tam) in j.comps.iter_mut().zip(&tamanos) {
            c.coef.resize(tam, 0);
        }
        self.filas_tira = k;
    }

    /// Si hay intervalos de reinicio alineados a filas de MCU (o es progresivo grande), decodifica toda la imagen en
    /// paralelo en `self.sal` y devuelve `true`.
    fn decodificar_en_paralelo(&mut self, j: &Jpeg, rep: &Repartir) -> bool {
        let n = j.comps.len();
        if n == 0 || j.ancho.saturating_mul(j.alto) < 65_536 {
            return false;
        }
        let red = self.reduccion;
        let lado = 8usize >> red;
        let (mw, mh) = (j.ancho.div_ceil(8 * j.hmax), j.alto.div_ceil(8 * j.vmax));
        let ancho_sal = j.ancho.div_ceil(1 << red);
        let alto_sal = j.alto.div_ceil(1 << red);
        let ycc = es_ycc(j, self.transforma);
        let fila_px = lado * j.vmax;
        let paso_px = ancho_sal * n;
        if !j.progresivo {
            if j.reinicio == 0 || !j.reinicio.is_multiple_of(mw) {
                return false;
            }
            let filas_int = j.reinicio / mw;
            let n_int = mh.div_ceil(filas_int);
            if n_int < 4 {
                return false;
            }
            let Some(inicios) = buscar_reinicios(&j.d, j.pos, n_int) else { return false };
            let Some(total_sal) = alto_sal.checked_mul(paso_px) else { return false };
            let Some(mut sal) = reservar_ceros(total_sal) else { return false };
            let por_grupo = n_int.div_ceil(32).max(1);
            let mut lotes: Vec<(usize, usize, Mutex<&mut [u8]>)> = Vec::new();
            let mut resto = sal.as_mut_slice();
            let mut g_ini = 0;
            while g_ini < n_int {
                let g_fin = (g_ini + por_grupo).min(n_int);
                let py0 = (g_ini * filas_int * fila_px).min(alto_sal);
                let py1 = (g_fin * filas_int * fila_px).min(alto_sal);
                let (trozo, sig) = resto.split_at_mut((py1 - py0) * paso_px);
                lotes.push((g_ini, g_fin, Mutex::new(trozo)));
                resto = sig;
                g_ini = g_fin;
            }
            let vacia = &self.vacia;
            let solo_dc = red == 3;
            rep(lotes.len(), &|idx| {
                let (g_ini, g_fin, ref mut_dst) = lotes[idx];
                let Ok(mut dst_lote) = mut_dst.lock() else { return };
                let mut coefs: Vec<Vec<i16>> = j.comps.iter().map(|c| vec![0i16; c.v * c.bw * 64]).collect();
                let mut planos: Vec<(Vec<u8>, usize)> = (0..n).map(|_| (Vec::new(), 0)).collect();
                let mut preds = vec![0i32; n];
                let py_base = (g_ini * filas_int * fila_px).min(alto_sal);
                for (off_k, &ini_pos) in inicios[g_ini..g_fin].iter().enumerate() {
                    let k = g_ini + off_k;
                    preds.fill(0);
                    let mut l = Lector { d: &j.d, pos: ini_pos, b: Bits { acum: 0, hay: 0, marcador: false } };
                    let f0 = k * filas_int;
                    let f1 = (f0 + filas_int).min(mh);
                    for fila in f0..f1 {
                        for m in 0..mw {
                            for (ci, c) in j.comps.iter().enumerate() {
                                let dc = j.dc[c.td].as_ref().unwrap_or(vacia);
                                let ac = j.ac[c.ta].as_ref().unwrap_or(vacia);
                                let cb = &mut coefs[ci];
                                for by in 0..c.v {
                                    for bx in 0..c.h {
                                        let i = (by * c.bw + m * c.h + bx) * 64;
                                        if let Some(b) = cb[i..].first_chunk_mut::<64>() {
                                            if solo_dc {
                                                bloque_dc(&mut l, dc, ac, b, &mut preds[ci]);
                                            } else {
                                                bloque(&mut l, dc, ac, b, &mut preds[ci]);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        let py = fila * fila_px;
                        let filas = fila_px.min(alto_sal.saturating_sub(py));
                        let off = (py - py_base) * paso_px;
                        let dst = &mut dst_lote[off..off + filas * paso_px];
                        pintar_fila_mcu(j, red, ycc, filas, &coefs, 0, &mut planos, dst);
                    }
                }
            });
            self.sal = sal;
            self.pos = 0;
            self.fila = mh;
            return true;
        }
        // Progresivo grande: los coeficientes ya están decodificados, se reparte IDCT + color por bandas.
        if mh < 8 || j.ancho.saturating_mul(j.alto) < 131_072 {
            return false;
        }
        let Some(total_sal) = alto_sal.checked_mul(paso_px) else { return false };
        let Some(mut sal) = reservar_ceros(total_sal) else { return false };
        let por_grupo = mh.div_ceil(32).max(1);
        let mut lotes: Vec<(usize, usize, Mutex<&mut [u8]>)> = Vec::new();
        let mut resto = sal.as_mut_slice();
        let mut f_ini = 0;
        while f_ini < mh {
            let f_fin = (f_ini + por_grupo).min(mh);
            let py0 = (f_ini * fila_px).min(alto_sal);
            let py1 = (f_fin * fila_px).min(alto_sal);
            let (trozo, sig) = resto.split_at_mut((py1 - py0) * paso_px);
            lotes.push((f_ini, f_fin, Mutex::new(trozo)));
            resto = sig;
            f_ini = f_fin;
        }
        let coefs_vacios: Vec<Vec<i16>> = Vec::new();
        rep(lotes.len(), &|idx| {
            let (f_ini, f_fin, ref mut_dst) = lotes[idx];
            let Ok(mut dst_lote) = mut_dst.lock() else { return };
            let mut planos: Vec<(Vec<u8>, usize)> = (0..n).map(|_| (Vec::new(), 0)).collect();
            let py_base = (f_ini * fila_px).min(alto_sal);
            for fila in f_ini..f_fin {
                let py = fila * fila_px;
                let filas = fila_px.min(alto_sal.saturating_sub(py));
                let off = (py - py_base) * paso_px;
                let dst = &mut dst_lote[off..off + filas * paso_px];
                pintar_fila_mcu(j, red, ycc, filas, &coefs_vacios, fila, &mut planos, dst);
            }
        });
        self.sal = sal;
        self.pos = 0;
        self.fila = mh;
        true
    }

    /// Pinta una fila o tira de MCU directamente en el destino si cabe y devuelve los bytes escritos.
    /// Si el lector pide menos, deja la tira completa en `sal` y la entrega por partes.
    fn siguiente(&mut self, destino: &mut [u8]) -> usize {
        self.sal.clear();
        self.pos = 0;
        let Some(j) = &mut self.j else { return 0 };
        let red = self.reduccion;
        let lado = 8usize >> red;
        let (mw, mh) = (j.ancho.div_ceil(8 * j.hmax), j.alto.div_ceil(8 * j.vmax));
        if self.fila >= mh {
            return 0;
        }
        let n = j.comps.len();
        let ycc = es_ycc(j, self.transforma);
        let ancho_sal = j.ancho.div_ceil(1 << red);
        let alto_sal = j.alto.div_ceil(1 << red);
        let fila_px = lado * j.vmax;
        let paso_px = ancho_sal * n;
        if !j.progresivo && self.filas_tira > 1
            && let Some(rep) = self.repartir.clone()
        {
            let f_ini = self.fila;
            let f_fin = (f_ini + self.filas_tira).min(mh);
            let num_filas = f_fin - f_ini;
            let d = std::mem::take(&mut j.d);
            let b = std::mem::replace(&mut self.bits, Bits { acum: 0, hay: 0, marcador: false });
            let mut l = Lector { d: &d, pos: j.pos, b };
            let vacia = &self.vacia;
            let solo_dc = red == 3;
            for df in 0..num_filas {
                for m in 0..mw {
                    if j.reinicio > 0 && self.en_reinicio == j.reinicio {
                        Jpeg::saltar_rst(&mut l);
                        Jpeg::reiniciar(&mut j.comps, &mut l);
                        self.en_reinicio = 0;
                    }
                    self.en_reinicio += 1;
                    for c in &mut j.comps {
                        let dc = j.dc[c.td].as_ref().unwrap_or(vacia);
                        let ac = j.ac[c.ta].as_ref().unwrap_or(vacia);
                        let fila_off = df * c.v * c.bw;
                        for by in 0..c.v {
                            for bx in 0..c.h {
                                let i = (fila_off + by * c.bw + m * c.h + bx) * 64;
                                if let Some(b) = c.coef[i..].first_chunk_mut::<64>() {
                                    if solo_dc {
                                        bloque_dc(&mut l, dc, ac, b, &mut c.pred);
                                    } else {
                                        bloque(&mut l, dc, ac, b, &mut c.pred);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            j.pos = l.pos;
            self.bits = l.b;
            j.d = d;
            let py_ini = (f_ini * fila_px).min(alto_sal);
            let py_fin = (f_fin * fila_px).min(alto_sal);
            let total_filas_px = py_fin - py_ini;
            let total = total_filas_px * paso_px;
            let directa = destino.len() >= total;
            let salida = if directa {
                &mut destino[..total]
            } else {
                self.sal.resize(total, 0);
                &mut self.sal[..]
            };
            if total_filas_px > 0 {
                if num_filas >= 2 {
                    let por_grupo = num_filas.div_ceil(32).max(1);
                    let mut lotes: Vec<(usize, usize, Mutex<&mut [u8]>)> = Vec::new();
                    let mut resto = salida;
                    let mut df_ini = 0;
                    while df_ini < num_filas {
                        let df_fin = (df_ini + por_grupo).min(num_filas);
                        let py0 = ((f_ini + df_ini) * fila_px).min(alto_sal);
                        let py1 = ((f_ini + df_fin) * fila_px).min(alto_sal);
                        let (trozo, sig) = resto.split_at_mut((py1 - py0) * paso_px);
                        lotes.push((df_ini, df_fin, Mutex::new(trozo)));
                        resto = sig;
                        df_ini = df_fin;
                    }
                    let j_ref: &Jpeg = j;
                    rep(lotes.len(), &|idx| {
                        let (df_ini, df_fin, ref mut_dst) = lotes[idx];
                        let Ok(mut dst_lote) = mut_dst.lock() else { return };
                        let mut planos: Vec<(Vec<u8>, usize)> = (0..n).map(|_| (Vec::new(), 0)).collect();
                        let py_base = ((f_ini + df_ini) * fila_px).min(alto_sal);
                        for df in df_ini..df_fin {
                            let py = ((f_ini + df) * fila_px).min(alto_sal);
                            let filas = fila_px.min(alto_sal.saturating_sub(py));
                            if filas == 0 {
                                continue;
                            }
                            let off = (py - py_base) * paso_px;
                            let dst = &mut dst_lote[off..off + filas * paso_px];
                            pintar_fila_mcu(j_ref, red, ycc, filas, &[], df, &mut planos, dst);
                        }
                    });
                } else {
                    if self.planos.len() != n {
                        self.planos = (0..n).map(|_| (Vec::new(), 0)).collect();
                    }
                    pintar_fila_mcu(j, red, ycc, total_filas_px, &[], 0, &mut self.planos, salida);
                }
            }
            self.fila = f_fin;
            return if directa { total } else { 0 };
        }
        if !j.progresivo {
            let d = std::mem::take(&mut j.d);
            let b = std::mem::replace(&mut self.bits, Bits { acum: 0, hay: 0, marcador: false });
            let mut l = Lector { d: &d, pos: j.pos, b };
            let vacia = &self.vacia;
            let solo_dc = red == 3;
            for m in 0..mw {
                if j.reinicio > 0 && self.en_reinicio == j.reinicio {
                    Jpeg::saltar_rst(&mut l);
                    Jpeg::reiniciar(&mut j.comps, &mut l);
                    self.en_reinicio = 0;
                }
                self.en_reinicio += 1;
                for c in &mut j.comps {
                    let dc = j.dc[c.td].as_ref().unwrap_or(vacia);
                    let ac = j.ac[c.ta].as_ref().unwrap_or(vacia);
                    for by in 0..c.v {
                        for bx in 0..c.h {
                            let i = (by * c.bw + m * c.h + bx) * 64;
                            if let Some(b) = c.coef[i..].first_chunk_mut::<64>() {
                                if solo_dc {
                                    bloque_dc(&mut l, dc, ac, b, &mut c.pred);
                                } else {
                                    bloque(&mut l, dc, ac, b, &mut c.pred);
                                }
                            }
                        }
                    }
                }
            }
            j.pos = l.pos;
            self.bits = l.b;
            j.d = d;
        }
        if self.planos.len() != n {
            self.planos = (0..n).map(|_| (Vec::new(), 0)).collect();
        }
        let filas = fila_px.min(alto_sal.saturating_sub(self.fila * fila_px));
        let total = filas * paso_px;
        let directa = destino.len() >= total;
        let salida = if directa {
            &mut destino[..total]
        } else {
            self.sal.resize(total, 0);
            &mut self.sal[..]
        };
        let fila_coef = if j.progresivo { self.fila } else { 0 };
        pintar_fila_mcu(j, red, ycc, filas, &[], fila_coef, &mut self.planos, salida);
        self.fila += 1;
        if directa { total } else { 0 }
    }
}

/// Decide si el JPEG está en YCbCr / YCCK según el marcador Adobe y `/ColorTransform`.
fn es_ycc(j: &Jpeg, transforma: Option<i64>) -> bool {
    let n = j.comps.len();
    let ids: [u8; 4] = std::array::from_fn(|k| j.comps.get(k).map_or(0, |c| c.id));
    match (n, j.adobe, transforma) {
        (3, Some(t), _) => t != 0,
        (3, None, Some(t)) => t != 0,
        (3, None, None) => &ids[..3] != b"RGB",
        (4, Some(t), _) => t == 2,
        (4, None, Some(t)) => t != 0,
        _ => false,
    }
}

/// Localiza el comienzo de cada intervalo de reinicio (`0xFF 0xD0..=0xD7`) en un barrido secuencial.
fn buscar_reinicios(d: &[u8], desde: usize, esperados: usize) -> Option<Vec<usize>> {
    let mut inicios = Vec::with_capacity(esperados);
    inicios.push(desde);
    let mut p = desde;
    let mut rst = 0u8;
    while p + 1 < d.len() && inicios.len() < esperados {
        let Some(rel) = d[p..].iter().position(|&b| b == 0xff) else { break };
        p += rel;
        while p + 1 < d.len() && d[p + 1] == 0xff {
            p += 1;
        }
        if p + 1 >= d.len() {
            break;
        }
        let m = d[p + 1];
        if m == 0x00 {
            p += 2;
        } else if m == 0xd0 + (rst & 7) {
            p += 2;
            rst = rst.wrapping_add(1);
            inicios.push(p);
        } else {
            return None;
        }
    }
    (inicios.len() == esperados).then_some(inicios)
}

/// Transforma una fila de MCU (IDCT + conversión de color) y la escribe en `sal`.
/// Si `coefs_fila` no está vacío, lee los coeficientes de ahí; si no, de `j.comps[ci].coef` desde `fila_coef`.
#[allow(clippy::too_many_arguments)]
fn pintar_fila_mcu(
    j: &Jpeg,
    red: u32,
    ycc: bool,
    filas: usize,
    coefs_fila: &[Vec<i16>],
    fila_coef: usize,
    planos: &mut [(Vec<u8>, usize)],
    sal: &mut [u8],
) {
    let lado = 8usize >> red;
    let n = j.comps.len();
    for (ci, (c, (p, pw))) in j.comps.iter().zip(planos.iter_mut()).enumerate() {
        let w = c.bw * lado;
        *pw = w;
        let tam = w * c.v * lado;
        if p.len() < tam {
            p.resize(tam, 0);
        }
        let coef: &[i16] = if coefs_fila.is_empty() { &c.coef } else { &coefs_fila[ci] };
        let base = if coefs_fila.is_empty() { fila_coef * c.v * c.bw } else { 0 };
        for by in 0..c.v {
            for bx in 0..c.bw {
                let i = (base + by * c.bw + bx) * 64;
                muestras(&coef[i..i + 64], &j.q[c.tq], &mut p[by * lado * w + bx * lado..], w, red);
            }
        }
    }
    let ancho_sal = j.ancho.div_ceil(1 << red);
    if n == 3 && ycc {
        let (c0, c1, c2) = (&j.comps[0], &j.comps[1], &j.comps[2]);
        let ((p0, w0), (p1, w1), (p2, w2)) = (&planos[0], &planos[1], &planos[2]);
        let (hm, vm) = (j.hmax, j.vmax);
        let igual_h = c0.h == hm && c1.h == hm && c2.h == hm;
        let mitad_c = c0.h == hm && c1.h * 2 == hm && c2.h * 2 == hm;
        for y in 0..filas {
            let fy = &p0[(y * c0.v / vm) * *w0..];
            let fb = &p1[(y * c1.v / vm) * *w1..];
            let fr = &p2[(y * c2.v / vm) * *w2..];
            let dst = &mut sal[y * ancho_sal * 3..(y + 1) * ancho_sal * 3];
            if igual_h {
                for (x, p) in dst.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    ycc_a_rgb(fy[x], fb[x], fr[x], p);
                }
            } else if mitad_c {
                fila_croma_mitad(fy, fb, fr, dst);
            } else {
                for (x, p) in dst.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                    ycc_a_rgb(fy[x * c0.h / hm], fb[x * c1.h / hm], fr[x * c2.h / hm], p);
                }
            }
        }
        return;
    }
    if n == 1 {
        let (p0, w0) = &planos[0];
        for y in 0..filas {
            let src = &p0[y * *w0..][..ancho_sal];
            sal[y * ancho_sal..(y + 1) * ancho_sal].copy_from_slice(src);
        }
        return;
    }
    for y in 0..filas {
        let linea = &mut sal[y * ancho_sal * n..(y + 1) * ancho_sal * n];
        for (k, (c, (p, w))) in j.comps.iter().zip(planos.iter()).enumerate() {
            let f = &p[(y * c.v / j.vmax) * *w..][..*w];
            if c.h == j.hmax {
                linea[k..].iter_mut().step_by(n).zip(f).for_each(|(s, v)| *s = *v);
            } else {
                let (h, m) = (c.h, j.hmax);
                linea[k..].iter_mut().step_by(n).enumerate().for_each(|(x, s)| *s = f[x * h / m]);
            }
        }
        if ycc {
            for p in linea.chunks_exact_mut(n) {
                let mut rgb = [0u8; 3];
                ycc_a_rgb(p[0], p[1], p[2], &mut rgb);
                // En YCCK lo que sale son las tintas al revés.
                [p[0], p[1], p[2]] = if n == 4 { [255 - rgb[0], 255 - rgb[1], 255 - rgb[2]] } else { rgb };
            }
        }
    }
}

/// En 4:2:2 y 4:2:0 cada pareja horizontal comparte la crominancia.
/// Expandir por tandas permite vectorizar la misma conversión que en 4:4:4.
fn fila_croma_mitad(fy: &[u8], fb: &[u8], fr: &[u8], dst: &mut [u8]) {
    let (tandas, resto) = dst.as_chunks_mut::<96>();
    let inicio = tandas.len() * 32;
    for (i, tanda) in tandas.iter_mut().enumerate() {
        let y = &fy[i * 32..][..32];
        let cb = &fb[i * 16..][..16];
        let cr = &fr[i * 16..][..16];
        let azul: [u8; 32] = std::array::from_fn(|x| cb[x / 2]);
        let rojo: [u8; 32] = std::array::from_fn(|x| cr[x / 2]);
        for (x, p) in tanda.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            ycc_a_rgb(y[x], azul[x], rojo[x], p);
        }
    }
    for (i, p) in resto.as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let x = inicio + i;
        ycc_a_rgb(fy[x], fb[x / 2], fr[x / 2], p);
    }
}

#[inline(always)]
fn ycc_a_rgb(y: u8, cb: u8, cr: u8, sal: &mut [u8]) {
    let y = (y as i32) << 16;
    let cb = cb as i32 - 128;
    let cr = cr as i32 - 128;
    sal[0] = ((y + 91_881 * cr + 32_768) >> 16).clamp(0, 255) as u8;
    sal[1] = ((y - 22_553 * cb - 46_802 * cr + 32_768) >> 16).clamp(0, 255) as u8;
    sal[2] = ((y + 116_130 * cb + 32_768) >> 16).clamp(0, 255) as u8;
}

impl Jpeg {
    /// Un barrido secuencial de algunos componentes, guardando los coeficientes.
    fn barrido_secuencial(&mut self, cuales: &[usize]) {
        let d = std::mem::take(&mut self.d);
        let mut l = Lector { d: &d, pos: self.pos, b: Bits { acum: 0, hay: 0, marcador: false } };
        Self::reiniciar(&mut self.comps, &mut l);
        let uno = cuales.len() == 1;
        let (mw, mh) = if uno {
            (self.comps[cuales[0]].rw, self.comps[cuales[0]].rh)
        } else {
            (self.ancho.div_ceil(8 * self.hmax), self.alto.div_ceil(8 * self.vmax))
        };
        let vacia = Huffman::new(&[0; 16], vec![]);
        for m in 0..mw * mh {
            if self.reinicio > 0 && m > 0 && m % self.reinicio == 0 {
                Self::saltar_rst(&mut l);
                Self::reiniciar(&mut self.comps, &mut l);
            }
            for &ci in cuales {
                let c = &mut self.comps[ci];
                let dc = self.dc[c.td].as_ref().unwrap_or(&vacia);
                let ac = self.ac[c.ta].as_ref().unwrap_or(&vacia);
                let (h, v) = if uno { (1, 1) } else { (c.h, c.v) };
                for by in 0..v {
                    for bx in 0..h {
                        let i = ((m / mw * v + by) * c.bw + m % mw * h + bx) * 64;
                        if let Some(b) = c.coef.get_mut(i..).and_then(|s| s.first_chunk_mut::<64>()) {
                            bloque(&mut l, dc, ac, b, &mut c.pred);
                        }
                    }
                }
            }
        }
        self.pos = l.pos;
        self.d = d;
    }
}

impl<O: Origen> Origen for Dct<O> {
    fn reparte(&self) -> bool {
        self.filas_tira > 1
    }

    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        if let Some(o) = self.origen.take() {
            self.abrir(o)?;
        }
        if self.pos == self.sal.len() {
            let escritos = self.siguiente(buf);
            if escritos != 0 {
                return Ok(escritos);
            }
        }
        let r = &self.sal[self.pos..];
        let n = r.len().min(buf.len());
        buf[..n].copy_from_slice(&r[..n]);
        self.pos += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn croma_mitad_igual_que_conversion_pixel_a_pixel() {
        let y: [u8; 129] = std::array::from_fn(|i| (i * 73) as u8);
        let cb: [u8; 65] = std::array::from_fn(|i| (i * 53) as u8);
        let cr: [u8; 65] = std::array::from_fn(|i| 255 - (i * 31) as u8);
        for ancho in 1..=y.len() {
            let mut salida = vec![0; ancho * 3];
            let c = ancho.div_ceil(2);
            fila_croma_mitad(&y[..ancho], &cb[..c], &cr[..c], &mut salida);
            for (x, p) in salida.as_chunks::<3>().0.iter().enumerate() {
                let mut esperado = [0; 3];
                ycc_a_rgb(y[x], cb[x / 2], cr[x / 2], &mut esperado);
                assert_eq!(*p, esperado, "ancho {ancho}, columna {x}");
            }
        }
    }

    #[test]
    fn idct_dispersas_y_completas_coinciden_con_la_definicion() {
        let base = |i: usize, k: usize| {
            if k == 0 {
                1.0 / 8.0f64.sqrt()
            } else {
                0.5 * (std::f64::consts::PI * ((2 * i + 1) * k) as f64 / 16.0).cos()
            }
        };
        let q = std::array::from_fn(|i| (1 + i % 6) as f32);
        for (alto, ancho) in [(1, 4), (4, 4), (4, 8), (8, 4), (8, 8)] {
            let b: [i16; 64] = std::array::from_fn(|i| {
                if i / 8 < alto && i % 8 < ancho { (i as i16 * 7) % 17 - 8 } else { 0 }
            });
            let mut salida = [17; 88];
            muestras_8(&b, &q, &mut salida, 11);
            for (y, fila) in salida.as_chunks::<11>().0.iter().enumerate() {
                for (x, &v) in fila[..8].iter().enumerate() {
                    let suma: f64 = (0..64).map(|i| b[i] as f64 * q[i] as f64 * base(x, i % 8) * base(y, i / 8)).sum();
                    assert!(v.abs_diff((suma + 128.5) as u8) <= 1);
                }
                assert_eq!(&fila[8..], &[17; 3]);
            }
        }
    }

    #[test]
    fn idct_constante_igual_que_dos_pasadas() {
        for red in [1, 2] {
            for dc in -1100..=1100 {
                let mut b = [0; 64];
                b[0] = dc;
                let mut rapido = [42; 32];
                let mut normal = rapido;
                muestras(&b, &[1.0; 64], &mut rapido, 8, red);
                // La frecuencia horizontal 4 se anula en ambas reducciones y fuerza la ruta general.
                b[4] = 1;
                muestras(&b, &[1.0; 64], &mut normal, 8, red);
                assert_eq!(rapido, normal, "reducción {red}, DC {dc}");
            }
        }
    }

    #[test]
    fn idct_reducida_igual_que_media_por_bloques() {
        let mut q = [0.0f32; 64];
        for (i, v) in q.iter_mut().enumerate() {
            *v = (2 + i % 4) as f32;
        }
        let mut x = 0x1234_5678u32;
        for _ in 0..40 {
            let mut b = [0i16; 64];
            for (i, v) in b.iter_mut().enumerate() {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                // Coeficientes pequeños para que ningún píxel sature 0 o 255 y la media sea exacta.
                let amp = if i == 0 { 20 } else { 2 };
                *v = ((x >> 16) as i16 % (2 * amp + 1)) - amp;
            }
            let mut full = [0u8; 64];
            muestras_8(&b, &q, &mut full, 8);
            assert!(full.iter().all(|&v| v > 0 && v < 255));
            // Comprobar 1/2 (4×4) contra la media exacta de cada 2×2 de `full`.
            let mut m4 = [0u8; 16];
            muestras_4(&b, &q, &mut m4, 4);
            for y in 0..4 {
                for x in 0..4 {
                    let s: i32 = [
                        full[2 * y * 8 + 2 * x],
                        full[2 * y * 8 + 2 * x + 1],
                        full[(2 * y + 1) * 8 + 2 * x],
                        full[(2 * y + 1) * 8 + 2 * x + 1],
                    ]
                    .into_iter()
                    .map(i32::from)
                    .sum();
                    assert!(
                        (m4[y * 4 + x] as i32 - (s + 2) / 4).abs() <= 1,
                        "m4({x},{y})={} avg={} full={:?}",
                        m4[y * 4 + x],
                        (s + 2) / 4,
                        [
                            full[2 * y * 8 + 2 * x],
                            full[2 * y * 8 + 2 * x + 1],
                            full[(2 * y + 1) * 8 + 2 * x],
                            full[(2 * y + 1) * 8 + 2 * x + 1],
                        ]
                    );
                }
            }
            // Comprobar 1/4 (2×2) contra la media exacta de cada 4×4 de `full`.
            let mut m2 = [0u8; 4];
            muestras_2(&b, &q, &mut m2, 2);
            for y in 0..2 {
                for x in 0..2 {
                    let mut s = 0i32;
                    for dy in 0..4 {
                        for dx in 0..4 {
                            s += full[(4 * y + dy) * 8 + 4 * x + dx] as i32;
                        }
                    }
                    assert!((m2[y * 2 + x] as i32 - (s + 8) / 16).abs() <= 1);
                }
            }
            // Comprobar 1/8 (1×1) contra la media exacta del bloque 8×8.
            let mut m1 = [0u8; 1];
            muestras_1(&b, &q, &mut m1);
            let s: i32 = full.iter().map(|&v| v as i32).sum();
            assert!((m1[0] as i32 - (s + 32) / 64).abs() <= 1);
        }
    }

    #[test]
    fn bits_swar_con_y_sin_relleno_ff() {
        // Mezcla de bytes normales y secuencias 0xFF 0x00 (byte stuffed) + marcador 0xFF 0xD9.
        let d = [0x12u8, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0x01, 0xff, 0x00, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x02, 0xff, 0xd9];
        let esperado = [0x12u8, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0x01, 0xff, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x02];
        for paso in [1u32, 3, 5, 7, 8, 11] {
            let mut b = Bits { acum: 0, hay: 0, marcador: false };
            let mut pos = 0;
            let mut bits_leidos = Vec::new();
            let total_bits = esperado.len() * 8;
            while bits_leidos.len() < total_bits {
                if b.hay < 32 {
                    b.llenar(&d, &mut pos);
                }
                let n = paso.min((total_bits - bits_leidos.len()) as u32);
                let v = b.bits(n);
                for k in (0..n).rev() {
                    bits_leidos.push(((v >> k) & 1) as u8);
                }
            }
            for (i, &exp) in esperado.iter().enumerate() {
                let mut byte = 0u8;
                for k in 0..8 {
                    byte = (byte << 1) | bits_leidos[i * 8 + k];
                }
                assert_eq!(byte, exp, "paso {paso}, byte {i}");
            }
        }
    }

    #[test]
    fn buscar_reinicios_salta_relleno_y_detecta_errores() {
        // Dos intervalos válidos con 0xFF 0x00 y relleno 0xFF 0xFF 0xD0, 0xFF 0xD1.
        let d = [0x11, 0xff, 0x00, 0x22, 0xff, 0xff, 0xd0, 0x33, 0xff, 0xd1, 0x44, 0xff, 0xd9];
        assert_eq!(buscar_reinicios(&d, 0, 3), Some(vec![0, 7, 10]));
        // Marcador fuera de secuencia -> None (se cae a secuencial).
        let mal = [0x11, 0xff, 0xd1, 0x33, 0xff, 0xd9];
        assert_eq!(buscar_reinicios(&mal, 0, 2), None);
    }

    #[test]
    fn paralelo_con_dri_igual_que_secuencial() {
        // JPEG gris sintético de 256×256 (32×32 bloques) con DRI = 32 (una fila de MCU por intervalo).
        let (w, h) = (256u16, 256u16);
        let mut d = vec![0xff, 0xd8];
        // DQT id=0, tabla toda de 1.
        d.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
        d.extend_from_slice(&[1u8; 64]);
        // SOF0: 8 bits, h, w, 1 componente (id=1, 1x1, q=0).
        d.extend_from_slice(&[0xff, 0xc0, 0x00, 0x0b, 0x08]);
        d.extend_from_slice(&h.to_be_bytes());
        d.extend_from_slice(&w.to_be_bytes());
        d.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
        // DHT DC id=0: 0 -> '0' (1 bit), 1 -> '10' (2 bits).
        let mut dc_cnt = [0u8; 16];
        dc_cnt[0] = 1;
        dc_cnt[1] = 1;
        d.extend_from_slice(&[0xff, 0xc4, 0x00, 21, 0x00]);
        d.extend_from_slice(&dc_cnt);
        d.extend_from_slice(&[0x00, 0x01]);
        // DHT AC id=0: EOB (0x00) -> '0' (1 bit).
        let mut ac_cnt = [0u8; 16];
        ac_cnt[0] = 1;
        d.extend_from_slice(&[0xff, 0xc4, 0x00, 20, 0x10]);
        d.extend_from_slice(&ac_cnt);
        d.push(0x00);
        // DRI = 32 (una fila de MCU por intervalo).
        d.extend_from_slice(&[0xff, 0xdd, 0x00, 0x04, 0x00, 32]);
        // SOS: 1 componente id=1, td=0 ta=0.
        d.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00]);
        for fila in 0..32usize {
            if fila > 0 {
                d.extend_from_slice(&[0xff, 0xd0 + ((fila - 1) & 7) as u8]);
            }
            // Cada bloque: DC=±1 según `fila + col` ('10' + bit signo) y AC=EOB ('0') = 4 bits -> 2 bloques por byte.
            for col in (0..32usize).step_by(2) {
                let s0 = ((fila + col) & 1) as u8;
                let s1 = ((fila + col + 1) & 1) as u8;
                let byte = ((0b1000 | (s0 << 1)) << 4) | (0b1000 | (s1 << 1));
                d.push(byte);
            }
        }
        d.extend_from_slice(&[0xff, 0xd9]);
        let rep: Repartir = std::sync::Arc::new(|n, f| {
            std::thread::scope(|s| {
                for i in 0..n {
                    s.spawn(move || f(i));
                }
            });
        });
        for red in 0..=3 {
            let seq = leer_todo(&mut Dct::con_reduccion(crate::EnMemoria::new(&d), None, red), 1 << 20).expect("seq");
            let par =
                leer_todo(&mut Dct::con_reparto(crate::EnMemoria::new(&d), None, red, Some(rep.clone())), 1 << 20).expect("par");
            assert_eq!(seq, par, "reduccion {red}");
        }
    }

    #[test]
    fn con_signo_sin_ramas_igual_que_t81() {
        for n in 1..=15u32 {
            let max = 1u32 << n;
            let paso = (max / 64).max(1);
            for raw in (0..max).step_by(paso as usize).chain([0, max / 2 - 1, max / 2, max - 1]) {
                let mut b = Bits { acum: (raw as u64) << (64 - n), hay: 64, marcador: false };
                let got = b.con_signo_nz(n);
                let esperado = if raw < (1 << (n - 1)) { raw as i32 - (1 << n) + 1 } else { raw as i32 };
                assert_eq!(got, esperado, "n={n} raw={raw}");
                assert_eq!(b.hay, 64 - n);
            }
        }
    }

    #[test]
    fn paralelo_sin_dri_igual_que_secuencial() {
        // JPEG baseline YCbCr 4:2:0 de 512×320 sin DRI (reinicio == 0) y con coeficientes AC no nulos.
        let (w, h) = (512u16, 320u16);
        let mut d = vec![0xff, 0xd8];
        // DQT id=0, tabla toda de 2.
        d.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
        d.extend_from_slice(&[2u8; 64]);
        // SOF0: 8 bits, h, w, 3 componentes 4:2:0 (Y=2x2, Cb=1x1, Cr=1x1).
        d.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08]);
        d.extend_from_slice(&h.to_be_bytes());
        d.extend_from_slice(&w.to_be_bytes());
        d.extend_from_slice(&[0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00]);
        // DHT DC id=0: 0 -> '0' (1 bit), 1 -> '10' (2 bits).
        let mut dc_cnt = [0u8; 16];
        dc_cnt[0] = 1;
        dc_cnt[1] = 1;
        d.extend_from_slice(&[0xff, 0xc4, 0x00, 21, 0x00]);
        d.extend_from_slice(&dc_cnt);
        d.extend_from_slice(&[0x00, 0x01]);
        // DHT AC id=0: EOB (0x00) -> '0' (1 bit), (run=0, size=1 -> 0x01) -> '10' (2 bits).
        let mut ac_cnt = [0u8; 16];
        ac_cnt[0] = 1;
        ac_cnt[1] = 1;
        d.extend_from_slice(&[0xff, 0xc4, 0x00, 21, 0x10]);
        d.extend_from_slice(&ac_cnt);
        d.extend_from_slice(&[0x00, 0x01]);
        // SOS: 3 componentes sin DRI.
        d.extend_from_slice(&[0xff, 0xda, 0x00, 0x0c, 0x03, 0x01, 0x00, 0x02, 0x00, 0x03, 0x00, 0x00, 0x3f, 0x00]);
        // Empaquetamos bits con relleno 0xFF 0x00 para 32×20 MCUs (6 bloques por MCU).
        let mut acum = 0u32;
        let mut nb = 0u32;
        let mut emitir = |bits: u32, len: u32| {
            acum = (acum << len) | bits;
            nb += len;
            while nb >= 8 {
                nb -= 8;
                let byte = ((acum >> nb) & 0xff) as u8;
                d.push(byte);
                if byte == 0xff {
                    d.push(0x00);
                }
            }
        };
        for m in 0..(32 * 20usize) {
            for b in 0..6usize {
                let s_dc = ((m + b) & 1) as u32;
                let s_ac = ((m ^ b) & 1) as u32;
                // DC: '10' + signo (3 bits); AC[1]: '10' + signo (3 bits); EOB: '0' (1 bit).
                emitir(0b100 | s_dc, 3);
                emitir(0b100 | s_ac, 3);
                emitir(0, 1);
            }
        }
        if nb > 0 {
            let byte = ((acum << (8 - nb)) & 0xff) as u8;
            d.push(byte);
            if byte == 0xff {
                d.push(0x00);
            }
        }
        d.extend_from_slice(&[0xff, 0xd9]);
        let rep: Repartir = std::sync::Arc::new(|n, f| {
            std::thread::scope(|s| {
                for i in 0..n {
                    s.spawn(move || f(i));
                }
            });
        });
        for red in 0..=3 {
            let seq = leer_todo(&mut Dct::con_reduccion(crate::EnMemoria::new(&d), None, red), 1 << 22).expect("seq");
            let mut dct_par = Dct::con_reparto(crate::EnMemoria::new(&d), None, red, Some(rep.clone()));
            let par = leer_todo(&mut dct_par, 1 << 22).expect("par");
            assert_eq!(seq, par, "sin DRI reduccion {red}");
            // Un lector que ofrece la imagen completa evita la copia. Con lecturas diminutas
            // la tira se conserva entre llamadas y debe producir exactamente los mismos bytes.
            for tam in [37, seq.len()] {
                let mut lector = Dct::con_reparto(crate::EnMemoria::new(&d), None, red, Some(rep.clone()));
                let mut buf = vec![0x5a; tam + 1];
                let mut n = 0;
                loop {
                    let k = lector.leer(&mut buf[..tam]).expect("leer JPEG");
                    if k == 0 {
                        break;
                    }
                    assert_eq!(&buf[..k], &seq[n..n + k]);
                    assert_eq!(buf[tam], 0x5a);
                    n += k;
                }
                assert_eq!(n, seq.len());
            }
            if red <= 1 {
                assert!(dct_par.reparte(), "esperaba tiras paralelas en reduccion {red}");
            }
        }
    }
}
