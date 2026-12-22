//! Inflate (RFC 1951): el núcleo que usan [`crate::Flate`], [`crate::inflar`] y el paralelo.
//!
//! Se puede parar y seguir en cualquier símbolo. Escribe en celdas de 8 bits, o de 16 cuando aún no se sabe
//! qué había antes: entonces lo copiado de la ventana desconocida se apunta con marcas (ver `paralelo.rs`).

/// Lo más lejos que se puede copiar.
pub const VENTANA: usize = 32 << 10;
/// Hueco que tiene que quedar en la salida para seguir.
pub const MARGEN: usize = 300;
/// Bytes de entrada que se conservan antes de la posición, por si hay que devolver los ya cargados.
pub const RESGUARDO: usize = 8;
/// Bytes con los que cabe seguro la cabecera de un bloque.
const CABECERA: usize = 400;

pub trait Celda: Copy + Default + From<u8> {
    /// Ocho celdas con las `d` primeras de `v` repetidas; `d` va de 1 a 7.
    fn repetir(v: [Self; 8], d: usize) -> [Self; 8];
}

/// Para `d` celdas de `bits` bits: un uno al principio de cada repetición. Multiplicar por esto las repite.
const fn repeticiones(bits: usize, tope: usize) -> [u128; 8] {
    let mut t = [1; 8];
    let mut d = 1;
    while d < 8 {
        let mut i = d * bits;
        while i < tope {
            t[d] |= 1 << i;
            i += d * bits;
        }
        d += 1;
    }
    t
}

impl Celda for u8 {
    #[inline(always)]
    fn repetir(v: [u8; 8], d: usize) -> [u8; 8] {
        const POR: [u128; 8] = repeticiones(8, 64);
        let v = u64::from_le_bytes(v) & ((1 << (8 * (d & 7))) - 1);
        v.wrapping_mul(POR[d & 7] as u64).to_le_bytes()
    }
}

impl Celda for u16 {
    #[inline(always)]
    fn repetir(v: [u16; 8], d: usize) -> [u16; 8] {
        const POR: [u128; 8] = repeticiones(16, 128);
        let v = v.iter().rev().fold(0u128, |a, &c| a << 16 | c as u128) & ((1 << (16 * (d & 7))) - 1);
        let v = v.wrapping_mul(POR[d & 7]);
        std::array::from_fn(|i| (v >> (16 * i)) as u16)
    }
}

/// Por qué se ha parado.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paso {
    /// Necesita más entrada.
    Falta,
    /// Necesita más sitio.
    Lleno,
    /// Acaba de terminar un bloque que no es el último.
    Bloque,
    /// Terminó el último bloque.
    Fin,
}

/// Los datos no son deflate.
#[derive(Debug)]
pub struct Corrupto;

/// Bits de las tablas principales; los códigos más largos siguen en otra.
const BITS_LIT: u32 = 12;
const BITS_DIST: u32 = 9;

// Entradas de las tablas: bits del código en 0..5; tipo en 5..7. Un literal lleva en 16.. sus bytes, en el 7
// si son dos y en 8.. los bits del primero solo. Una base lleva en 0..5 los bits del código y los extra juntos, en
// 8.. los del código solo y en 16.. el valor (en `LARGOS` y `DISTANCIAS`, en 8.. los extra).
const TIPO: u32 = 3 << 5;
const BASE: u32 = 1 << 5;
const OTRA: u32 = 2 << 5;
const FIN: u32 = 3 << 5 | 1 << 7;
const MAL: u32 = 3 << 5;
const DOS: u32 = 1 << 7;

const fn bases<const K: usize>(ini: u32, sin: usize, por: usize) -> [u32; K] {
    let mut t = [0; K];
    let (mut i, mut v) = (0, ini);
    while i < K {
        let extra = if i < sin { 0 } else { ((i - sin) / por + 1) as u32 };
        t[i] = BASE | extra << 8 | v << 16;
        v += 1 << extra;
        i += 1;
    }
    t
}

const LARGOS: [u32; 29] = {
    let mut t = bases::<29>(3, 8, 4);
    t[28] = BASE | 258 << 16;
    t
};
const DISTANCIAS: [u32; 30] = bases::<30>(1, 4, 2);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Estado {
    Cabecera,
    Codigos,
    Crudo(usize),
    Fin,
}

/// Construye la tabla de un código canónico. `que`: la entrada de cada símbolo, sin sus bits.
fn tabla(largos: &[u8], bits: u32, t: &mut [u32], otras: &mut Vec<u32>, que: impl Fn(usize) -> u32) -> Result<(), Corrupto> {
    let mut cuantos = [0u32; 16];
    for &l in largos {
        cuantos[l as usize] += 1;
    }
    cuantos[0] = 0;
    let mut libre = 1i32;
    let mut codigo = [0u32; 17];
    for l in 1..16 {
        libre = libre * 2 - cuantos[l] as i32;
        if libre < 0 {
            return Err(Corrupto);
        }
        codigo[l + 1] = (codigo[l] + cuantos[l]) << 1;
    }
    // Un código incompleto solo vale si no llega a haber dos símbolos.
    if libre > 0 && cuantos.iter().sum::<u32>() > 1 {
        return Err(Corrupto);
    }
    t.fill(MAL);
    otras.clear();
    for (s, &l) in largos.iter().enumerate().filter(|l| *l.1 > 0) {
        let l = l as u32;
        let c = codigo[l as usize];
        codigo[l as usize] += 1;
        let c = c.reverse_bits() >> (32 - l);
        let e = match que(s) {
            e if e & TIPO == BASE => e & !(31 << 8) | l << 8 | (l + (e >> 8 & 31)),
            e => e | l,
        };
        if l <= bits {
            for i in (c as usize..t.len()).step_by(1 << l) {
                t[i] = e;
            }
        } else {
            let p = &mut t[c as usize & ((1 << bits) - 1)];
            if *p == MAL {
                *p = OTRA | (otras.len() as u32) << 16;
                otras.resize(otras.len() + (1 << (15 - bits)), MAL);
            }
            let o = &mut otras[(*p >> 16) as usize..][..1 << (15 - bits)];
            for i in ((c >> bits) as usize..o.len()).step_by(1 << (l - bits)) {
                o[i] = e;
            }
        }
    }
    Ok(())
}

pub struct Inflador {
    /// Bits cargados sin usar, y cuántos son de fiar.
    buf: u64,
    n: u32,
    estado: Estado,
    ultimo: bool,
    lit: Box<[u32; 1 << BITS_LIT]>,
    lit2: Vec<u32>,
    dist: Box<[u32; 1 << BITS_DIST]>,
    dist2: Vec<u32>,
}

/// El valor de una base con sus bits extra, que están en `buf` detrás del código.
#[inline(always)]
fn valor(x: u32, buf: u64) -> usize {
    (x >> 16) as usize + ((buf & ((1 << (x & 31)) - 1)) >> (x >> 8 & 31)) as usize
}

#[inline(always)]
fn carga(e: &[u8], p: usize) -> u64 {
    let mut b = [0; 8];
    b.copy_from_slice(&e[p..p + 8]);
    u64::from_le_bytes(b)
}

impl Inflador {
    pub fn new() -> Inflador {
        Inflador {
            buf: 0,
            n: 0,
            estado: Estado::Cabecera,
            ultimo: false,
            lit: Box::new([MAL; 1 << BITS_LIT]),
            lit2: vec![],
            dist: Box::new([MAL; 1 << BITS_DIST]),
            dist2: vec![],
        }
    }

    /// Empieza un bloque en el bit `bit` de `e`; deja en `pos` el byte siguiente a lo cargado.
    pub fn empezar(&mut self, e: &[u8], bit: usize, pos: &mut usize) {
        (self.buf, self.n, self.estado, self.ultimo) = (0, 0, Estado::Cabecera, false);
        *pos = bit / 8;
        if let (r @ 1.., Some(&b)) = (bit % 8, e.get(*pos)) {
            self.buf = (b >> r) as u64;
            self.n = 8 - r as u32;
            *pos += 1;
        }
    }

    /// Bit de la entrada por el que va.
    pub fn bit(&self, pos: usize) -> usize {
        pos * 8 - self.n as usize
    }

    /// Carga de byte en byte, hasta donde haya.
    fn llenar(&mut self, e: &[u8], pos: &mut usize) {
        while self.n <= 56 {
            let Some(&b) = e.get(*pos) else { break };
            self.buf |= (b as u64) << self.n;
            self.n += 8;
            *pos += 1;
        }
        if self.n < 64 {
            self.buf &= (1 << self.n) - 1;
        }
    }

    fn quitar(&mut self, k: u32) {
        self.buf >>= k;
        self.n -= k;
    }

    /// Lee `k` bits; `None` si no hay.
    fn bits(&mut self, e: &[u8], pos: &mut usize, k: u32) -> Option<u32> {
        if self.n < k {
            self.llenar(e, pos);
            if self.n < k {
                return None;
            }
        }
        let v = self.buf as u32 & ((1 << k) - 1);
        self.quitar(k);
        Some(v)
    }

    /// La cabecera de un bloque. `None` si no está entera.
    fn cabecera(&mut self, e: &[u8], pos: &mut usize) -> Option<Result<(), Corrupto>> {
        let ultimo = self.bits(e, pos, 1)? == 1;
        self.estado = match self.bits(e, pos, 2)? {
            0 => {
                self.quitar(self.n % 8);
                let (a, b) = (self.bits(e, pos, 16)?, self.bits(e, pos, 16)?);
                if a != b ^ 0xffff {
                    return Some(Err(Corrupto));
                }
                // Los bytes que ya se habían cargado vuelven a la entrada.
                *pos -= self.n as usize / 8;
                (self.buf, self.n) = (0, 0);
                Estado::Crudo(a as usize)
            }
            1 => {
                let mut l = [8u8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                if let Err(e) = self.tablas(&l, &[5; 32]) {
                    return Some(Err(e));
                }
                Estado::Codigos
            }
            2 => {
                let hl = self.bits(e, pos, 5)? as usize + 257;
                let hd = self.bits(e, pos, 5)? as usize + 1;
                let hc = self.bits(e, pos, 4)? as usize + 4;
                if hl > 286 || hd > 30 {
                    return Some(Err(Corrupto));
                }
                let mut l = [0u8; 19];
                for &i in &[16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15][..hc] {
                    l[i] = self.bits(e, pos, 3)? as u8;
                }
                let mut t = [0u32; 128];
                if let Err(e) = tabla(&l, 7, &mut t, &mut vec![], |s| (s as u32) << 16) {
                    return Some(Err(e));
                }
                let mut l = [0u8; 286 + 30 + 138];
                let mut i = 0;
                while i < hl + hd {
                    self.llenar(e, pos);
                    let c = t[self.buf as usize & 127];
                    if c == MAL {
                        return Some(Err(Corrupto));
                    }
                    if self.n < c & 31 {
                        return None;
                    }
                    self.quitar(c & 31);
                    let (v, veces) = match c >> 16 {
                        16 if i == 0 => return Some(Err(Corrupto)),
                        16 => (l[i - 1], 3 + self.bits(e, pos, 2)?),
                        17 => (0, 3 + self.bits(e, pos, 3)?),
                        18 => (0, 11 + self.bits(e, pos, 7)?),
                        v => (v as u8, 1),
                    };
                    l[i..i + veces as usize].fill(v);
                    i += veces as usize;
                }
                // Sin final de bloque no se podría salir de él.
                if i != hl + hd || l[256] == 0 {
                    return Some(Err(Corrupto));
                }
                if let Err(e) = self.tablas(&l[..hl], &l[hl..hl + hd]) {
                    return Some(Err(e));
                }
                Estado::Codigos
            }
            _ => return Some(Err(Corrupto)),
        };
        self.ultimo = ultimo;
        Some(Ok(()))
    }

    fn tablas(&mut self, lit: &[u8], dist: &[u8]) -> Result<(), Corrupto> {
        tabla(lit, BITS_LIT, &mut self.lit[..], &mut self.lit2, |s| match s {
            0..256 => (s as u32) << 16,
            256 => FIN,
            _ => LARGOS.get(s - 257).copied().unwrap_or(MAL),
        })?;
        tabla(dist, BITS_DIST, &mut self.dist[..], &mut self.dist2, |s| DISTANCIAS.get(s).copied().unwrap_or(MAL))?;
        // Dos literales seguidos que quepan en los bits de la tabla salen de una vez. De arriba abajo, para que
        // los siguientes estén todavía sin juntar.
        for i in (0..1usize << BITS_LIT).rev() {
            let a = self.lit[i];
            if a & TIPO != 0 {
                continue;
            }
            let k = a & 31;
            let b = self.lit[i >> k];
            self.lit[i] = if b & TIPO == 0 && k + (b & 31) <= BITS_LIT {
                (k + (b & 31)) | DOS | k << 8 | (a >> 16 & 255) << 16 | (b >> 16 & 255) << 24
            } else {
                a | k << 8
            };
        }
        Ok(())
    }

    /// Decodifica de `e` (desde `pos`) a `s` (desde `q`; lo de antes es la ventana) hasta que algo lo pare.
    /// `todo`: si `e` llega hasta el final de los datos; entonces `Falta` quiere decir que están cortados.
    pub fn avanzar<T: Celda>(
        &mut self,
        e: &[u8],
        pos: &mut usize,
        todo: bool,
        s: &mut [T],
        q: &mut usize,
    ) -> Result<Paso, Corrupto> {
        loop {
            match self.estado {
                Estado::Fin => return Ok(Paso::Fin),
                Estado::Cabecera => {
                    if !todo && e.len() - *pos < CABECERA {
                        return Ok(Paso::Falta);
                    }
                    match self.cabecera(e, pos) {
                        Some(r) => r?,
                        None => return Ok(Paso::Falta),
                    }
                }
                Estado::Crudo(0) => return Ok(self.acabar()),
                Estado::Crudo(k) => {
                    let k2 = k.min(e.len() - *pos).min(s.len().saturating_sub(*q + MARGEN));
                    s[*q..*q + k2].iter_mut().zip(&e[*pos..]).for_each(|(s, &e)| *s = e.into());
                    *q += k2;
                    *pos += k2;
                    self.estado = Estado::Crudo(k - k2);
                    if k2 < k {
                        return Ok(if *pos == e.len() { Paso::Falta } else { Paso::Lleno });
                    }
                }
                Estado::Codigos => {
                    if self.deprisa(e, pos, s, q)? || self.despacio(e, pos, s, q)? {
                        return Ok(self.acabar());
                    }
                    if *q + MARGEN > s.len() {
                        return Ok(Paso::Lleno);
                    }
                    if e.len() - *pos < 16 {
                        return Ok(Paso::Falta);
                    }
                }
            }
        }
    }

    fn acabar(&mut self) -> Paso {
        self.estado = if self.ultimo { Estado::Fin } else { Estado::Cabecera };
        if self.ultimo { Paso::Fin } else { Paso::Bloque }
    }

    /// El bucle rápido, mientras sobren entrada y sitio. Da si terminó el bloque.
    fn deprisa<T: Celda>(&mut self, e: &[u8], pos: &mut usize, s: &mut [T], q: &mut usize) -> Result<bool, Corrupto> {
        const ML: u64 = (1 << BITS_LIT) - 1;
        const MD: u64 = (1 << BITS_DIST) - 1;
        let (mut buf, mut n, mut p, mut w) = (self.buf, self.n, *pos, *q);
        let (lit, dist) = (&*self.lit, &*self.dist);
        let r = loop {
            if p + 16 > e.len() || w + MARGEN > s.len() {
                break Ok(false);
            }
            // Quedan al menos 56 bits.
            macro_rules! cargar {
                () => {
                    buf |= carga(e, p) << n;
                    p += ((63 - n) >> 3) as usize;
                    n |= 56;
                };
            }
            macro_rules! literal {
                ($x:expr) => {{
                    let d = &mut s[w..w + 2];
                    d[0] = (($x >> 16) as u8).into();
                    d[1] = (($x >> 24) as u8).into();
                    w += 1 + ($x >> 7 & 1) as usize;
                    buf >>= $x & 31;
                    n -= $x & 31;
                }};
            }
            cargar!();
            let mut x = lit[(buf & ML) as usize];
            if x & TIPO == 0 {
                literal!(x);
                x = lit[(buf & ML) as usize];
                if x & TIPO == 0 {
                    literal!(x);
                    x = lit[(buf & ML) as usize];
                    if x & TIPO == 0 {
                        literal!(x);
                        x = lit[(buf & ML) as usize];
                        if x & TIPO == 0 {
                            literal!(x);
                            continue;
                        }
                    }
                }
                cargar!();
            }
            if x & TIPO == OTRA {
                x = self.lit2[(x >> 16) as usize + (buf >> BITS_LIT) as usize % (1 << (15 - BITS_LIT))];
                if x & TIPO == 0 {
                    s[w] = ((x >> 16) as u8).into();
                    w += 1;
                    buf >>= x & 31;
                    n -= x & 31;
                    continue;
                }
            }
            if x & TIPO != BASE {
                if x & DOS == 0 {
                    break Err(Corrupto);
                }
                buf >>= x & 31;
                n -= x & 31;
                break Ok(true);
            }
            let largo = valor(x, buf);
            buf >>= x & 31;
            n -= x & 31;
            let mut y = dist[(buf & MD) as usize];
            if y & TIPO == OTRA {
                y = self.dist2[(y >> 16) as usize + (buf >> BITS_DIST) as usize % (1 << (15 - BITS_DIST))];
            }
            if y & TIPO != BASE {
                break Err(Corrupto);
            }
            let d = valor(y, buf);
            buf >>= y & 31;
            n -= y & 31;
            if d > w {
                break Err(Corrupto);
            }
            copiar(s, w, d, largo);
            w += largo;
        };
        (self.buf, self.n, *pos, *q) = (buf, n, p, w);
        r
    }

    /// Símbolo a símbolo, cerca del final de la entrada. Da si terminó el bloque.
    fn despacio<T: Celda>(&mut self, e: &[u8], pos: &mut usize, s: &mut [T], q: &mut usize) -> Result<bool, Corrupto> {
        while *q + MARGEN <= s.len() && *pos + 16 > e.len() {
            self.llenar(e, pos);
            let otra = |x: u32, t: &[u32], b: u32| {
                if x & TIPO == OTRA { t[(x >> 16) as usize + (self.buf >> b) as usize % (1 << (15 - b))] } else { x }
            };
            let mut x = otra(self.lit[self.buf as usize % (1 << BITS_LIT)], &self.lit2, BITS_LIT);
            if x & TIPO == 0 && x & DOS != 0 && x & 31 > self.n {
                // Solo cabe el primero.
                x = x & 0xff_0000 | x >> 8 & 31;
            }
            if x & 31 > self.n {
                return Ok(false);
            }
            match x & TIPO {
                0 => {
                    s[*q] = ((x >> 16) as u8).into();
                    s[*q + 1] = ((x >> 24) as u8).into();
                    *q += 1 + (x >> 7 & 1) as usize;
                    self.quitar(x & 31);
                }
                BASE => {
                    let largo = valor(x, self.buf);
                    let usados = x & 31;
                    let r = self.buf >> usados;
                    let mut y = self.dist[r as usize % (1 << BITS_DIST)];
                    if y & TIPO == OTRA {
                        y = self.dist2[(y >> 16) as usize + (r >> BITS_DIST) as usize % (1 << (15 - BITS_DIST))];
                    }
                    let usados = usados + (y & 31);
                    if usados > self.n || y & TIPO != BASE && self.n < 48 {
                        return Ok(false);
                    }
                    let d = valor(y, r);
                    if y & TIPO != BASE || d > *q {
                        return Err(Corrupto);
                    }
                    self.quitar(usados);
                    copiar(s, *q, d, largo);
                    *q += largo;
                }
                _ if x & DOS != 0 => {
                    self.quitar(x & 31);
                    return Ok(true);
                }
                _ if self.n < 15 => return Ok(false),
                _ => return Err(Corrupto),
            }
        }
        Ok(false)
    }
}

/// Copia `largo` celdas de `d` más atrás; puede escribir algo de más dentro del margen.
#[inline(always)]
fn copiar<T: Celda>(s: &mut [T], q: usize, d: usize, largo: usize) {
    const K: usize = 8;
    let ocho = |s: &[T], i: usize| -> [T; K] {
        let mut t = [T::default(); K];
        t.copy_from_slice(&s[i..][..K]);
        t
    };
    if d >= K {
        // Casi todas las copias son cortas: las dos primeras se hacen sin mirar.
        let t = ocho(s, q - d);
        s[q..][..K].copy_from_slice(&t);
        let t = ocho(s, q - d + K);
        s[q + K..][..K].copy_from_slice(&t);
        let mut i = 2 * K;
        while i < largo {
            let t = ocho(s, q - d + i);
            s[q + i..][..K].copy_from_slice(&t);
            i += K;
        }
    } else {
        // Las `d` celdas, repetidas hasta llenar ocho, se escriben cada tantas como repeticiones enteras caben.
        // Aquí `d` va de 1 a 7: lo de más atrás de la salida ya se ha descartado.
        let t = T::repetir(ocho(s, (q - d).min(s.len() - K)), d);
        let paso = K - K % d;
        let mut i = 0;
        while i < largo {
            s[q + i..][..K].copy_from_slice(&t);
            i += paso;
        }
    }
}
