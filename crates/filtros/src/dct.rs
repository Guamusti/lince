//! DCTDecode: JPEG secuencial y progresivo con Huffman (ITU T.81), de 8 bits.
//!
//! Los coeficientes de un JPEG progresivo se guardan enteros; los secuenciales se decodifican y se
//! entregan fila de bloques a fila de bloques.

use crate::{Cabecera, ErrorFiltro, Origen, leer_todo};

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

const RAPIDOS: u32 = 9;

#[derive(Clone)]
struct Huffman {
    /// Para los códigos de hasta 9 bits: valor y longitud.
    rapida: Vec<(u8, u8)>,
    /// Por longitud: primer código que ya no es de esa longitud, y qué restarle para dar con el valor.
    tope: [i32; 18],
    resta: [i32; 17],
    valores: Vec<u8>,
}

/// Componentes de un barrido y sus parámetros (Ss, Se, Ah, Al).
type Barrido = (Vec<usize>, [usize; 4]);

impl Huffman {
    fn new(cuentas: &[u8; 16], valores: Vec<u8>) -> Huffman {
        let mut h =
            Huffman { rapida: vec![(0, 0); 1 << RAPIDOS], tope: [0; 18], resta: [0; 17], valores };
        let (mut codigo, mut k) = (0i32, 0i32);
        for l in 1..=16usize {
            h.resta[l] = codigo - k;
            for _ in 0..cuentas[l - 1] {
                if l as u32 <= RAPIDOS {
                    let ini = (codigo as usize) << (RAPIDOS as usize - l);
                    let v = h.valores.get(k as usize).copied().unwrap_or(0);
                    let fin = (ini + (1 << (RAPIDOS as usize - l))).min(1 << RAPIDOS);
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
    /// Un valor con signo de n bits (T.81, F.2.2.1).
    #[inline]
    fn con_signo(&mut self, n: u32) -> i32 {
        let v = self.bits(n);
        if n > 0 && v < 1 << (n - 1) { v - (1 << n) + 1 } else { v }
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
    q: [[u16; 64]; 4],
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
                self.q[i][ZIGZAG[k] as usize] = v;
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
fn bloque(l: &mut Lector, dc: &Huffman, ac: &Huffman, b: &mut [i16], pred: &mut i32) {
    b.fill(0);
    let t = l.simbolo(dc).min(15);
    *pred = pred.wrapping_add(l.recibir(t as u32));
    b[0] = *pred as i16;
    let mut k = 1;
    while k < 64 {
        let rs = l.simbolo(ac);
        let (r, s) = ((rs >> 4) as usize, (rs & 15) as u32);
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
        b[ZIGZAG[k] as usize] = l.recibir(s) as i16;
        k += 1;
    }
}

/// Transformada inversa de 8 valores (o de 8 columnas a la vez).
#[inline(always)]
fn idct8(v: [[f32; 8]; 8]) -> [[f32; 8]; 8] {
    // cos(kπ/16) / 2
    const C: [f32; 8] =
        [0.353_553_4, 0.490_392_64, 0.461_939_77, 0.415_734_8, 0.353_553_4, 0.277_785_12, 0.191_341_72, 0.097_545_16];
    let mut s = [[0.0f32; 8]; 8];
    for i in 0..8 {
        let x: [f32; 8] = std::array::from_fn(|k| v[k][i]);
        let (a, b) = (C[4] * (x[0] + x[4]), C[4] * (x[0] - x[4]));
        let (c, d) = (C[2] * x[2] + C[6] * x[6], C[6] * x[2] - C[2] * x[6]);
        let e = [a + c, b + d, b - d, a - c];
        let o = [
            C[1] * x[1] + C[3] * x[3] + C[5] * x[5] + C[7] * x[7],
            C[3] * x[1] - C[7] * x[3] - C[1] * x[5] - C[5] * x[7],
            C[5] * x[1] - C[1] * x[3] + C[7] * x[5] + C[3] * x[7],
            C[7] * x[1] - C[5] * x[3] + C[3] * x[5] - C[1] * x[7],
        ];
        for k in 0..4 {
            s[k][i] = e[k] + o[k];
            s[7 - k][i] = e[k] - o[k];
        }
    }
    s
}

fn traspuesta(v: [[f32; 8]; 8]) -> [[f32; 8]; 8] {
    std::array::from_fn(|i| std::array::from_fn(|j| v[j][i]))
}

/// Descuantiza y transforma un bloque a muestras de 8 bits.
fn muestras(b: &[i16], q: &[u16; 64], sal: &mut [u8], paso: usize) {
    if b[1..].iter().all(|&v| v == 0) {
        let v = (b[0] as f32 * q[0] as f32 / 8.0 + 128.5).clamp(0.0, 255.0) as u8;
        (0..8).for_each(|y| sal[y * paso..][..8].fill(v));
        return;
    }
    let v: [[f32; 8]; 8] =
        std::array::from_fn(|i| std::array::from_fn(|j| b[8 * i + j] as f32 * q[8 * i + j] as f32));
    let r = traspuesta(idct8(traspuesta(idct8(v))));
    for (y, f) in r.iter().enumerate() {
        for (s, v) in sal[y * paso..][..8].iter_mut().zip(f) {
            *s = (v + 128.5).clamp(0.0, 255.0) as u8;
        }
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
                return Some(Cabecera { ancho, alto, canales: n, todos: n, jpx: false, niveles: 0 });
            }
            _ => p += 2 + u16::from_be_bytes([d[p + 2], d[p + 3]]) as usize,
        }
    }
    None
}

/// Decodifica un JPEG: filas de componentes de 8 bits entrelazados.
pub struct Dct<O: Origen> {
    origen: Option<O>,
    /// `/ColorTransform` de los parámetros.
    transforma: Option<i64>,
    j: Option<Jpeg>,
    sal: Vec<u8>,
    pos: usize,
    /// Siguiente fila de MCU.
    fila: usize,
    bits: Bits,
    en_reinicio: usize,
}

impl<O: Origen> Dct<O> {
    pub fn new(origen: O, transforma: Option<i64>) -> Self {
        Dct {
            origen: Some(origen),
            transforma,
            j: None,
            sal: vec![],
            pos: 0,
            fila: 0,
            bits: Bits { acum: 0, hay: 0, marcador: false },
            en_reinicio: 0,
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
            q: [[1; 64]; 4],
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
        self.j = Some(j);
        Ok(())
    }

    /// Decodifica la siguiente fila de MCU y la deja en `sal`.
    fn siguiente(&mut self) {
        self.sal.clear();
        self.pos = 0;
        let Some(j) = &mut self.j else { return };
        let (mw, mh) = (j.ancho.div_ceil(8 * j.hmax), j.alto.div_ceil(8 * j.vmax));
        if self.fila >= mh {
            return;
        }
        if !j.progresivo {
            let d = std::mem::take(&mut j.d);
            let b = std::mem::replace(&mut self.bits, Bits { acum: 0, hay: 0, marcador: false });
            let mut l = Lector { d: &d, pos: j.pos, b };
            let vacia = Huffman::new(&[0; 16], vec![]);
            for m in 0..mw {
                if j.reinicio > 0 && self.en_reinicio == j.reinicio {
                    Jpeg::saltar_rst(&mut l);
                    Jpeg::reiniciar(&mut j.comps, &mut l);
                    self.en_reinicio = 0;
                }
                self.en_reinicio += 1;
                for c in &mut j.comps {
                    let dc = j.dc[c.td].as_ref().unwrap_or(&vacia);
                    let ac = j.ac[c.ta].as_ref().unwrap_or(&vacia);
                    for by in 0..c.v {
                        for bx in 0..c.h {
                            let i = (by * c.bw + m * c.h + bx) * 64;
                            bloque(&mut l, dc, ac, &mut c.coef[i..i + 64], &mut c.pred);
                        }
                    }
                }
            }
            j.pos = l.pos;
            self.bits = l.b;
            j.d = d;
        }
        // Cada componente a muestras, en filas de MCU enteras.
        let planos: Vec<(Vec<u8>, usize)> = j
            .comps
            .iter()
            .map(|c| {
                let w = c.bw * 8;
                let mut p = vec![0u8; w * c.v * 8];
                let base = if j.progresivo { self.fila * c.v * c.bw } else { 0 };
                for by in 0..c.v {
                    for bx in 0..c.bw {
                        let i = (base + by * c.bw + bx) * 64;
                        muestras(&c.coef[i..i + 64], &j.q[c.tq], &mut p[by * 8 * w + bx * 8..], w);
                    }
                }
                (p, w)
            })
            .collect();
        let n = j.comps.len();
        let ids: Vec<u8> = j.comps.iter().map(|c| c.id).collect();
        let ycc = match (n, j.adobe, self.transforma) {
            (3, Some(t), _) => t != 0,
            (3, None, Some(t)) => t != 0,
            (3, None, None) => ids != b"RGB",
            (4, Some(t), _) => t == 2,
            (4, None, Some(t)) => t != 0,
            _ => false,
        };
        let filas = (8 * j.vmax).min(j.alto - self.fila * 8 * j.vmax);
        self.sal.reserve(filas * j.ancho * n);
        let mut linea = vec![0u8; j.ancho * n];
        for y in 0..filas {
            for (k, (c, (p, w))) in j.comps.iter().zip(&planos).enumerate() {
                let f = &p[(y * c.v / j.vmax) * w..][..*w];
                if c.h == j.hmax {
                    linea[k..].iter_mut().step_by(n).zip(f).for_each(|(s, v)| *s = *v);
                } else {
                    let (h, m) = (c.h, j.hmax);
                    linea[k..].iter_mut().step_by(n).enumerate().for_each(|(x, s)| *s = f[x * h / m]);
                }
            }
            if ycc {
                for p in linea.chunks_exact_mut(n) {
                    let (y, cb, cr) = (p[0] as f32 + 0.5, p[1] as f32 - 128.0, p[2] as f32 - 128.0);
                    let r = (y + 1.402 * cr).clamp(0.0, 255.0) as u8;
                    let g = (y - 0.344_136 * cb - 0.714_136 * cr).clamp(0.0, 255.0) as u8;
                    let b = (y + 1.772 * cb).clamp(0.0, 255.0) as u8;
                    // En YCCK lo que sale son las tintas al revés.
                    [p[0], p[1], p[2]] = if n == 4 { [255 - r, 255 - g, 255 - b] } else { [r, g, b] };
                }
            }
            self.sal.extend_from_slice(&linea);
        }
        self.fila += 1;
    }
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
                        if let Some(b) = c.coef.get_mut(i..i + 64) {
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
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        if let Some(o) = self.origen.take() {
            self.abrir(o)?;
        }
        if self.pos == self.sal.len() {
            self.siguiente();
        }
        let r = &self.sal[self.pos..];
        let n = r.len().min(buf.len());
        buf[..n].copy_from_slice(&r[..n]);
        self.pos += n;
        Ok(n)
    }
}
