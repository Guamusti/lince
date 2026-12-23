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
const BITS_JUNTA: u32 = 11;

// Entradas de las tablas: bits del código en 0..5; tipo en 5..7. Un literal lleva en 16.. su byte. Una base lleva
// en 0..5 los bits del código y los extra juntos, en 8.. los del código solo y en 16.. el valor (en `LARGOS` y
// `DISTANCIAS`, en 8.. los extra).
const TIPO: u32 = 3 << 5;
const BASE: u32 = 1 << 5;
const OTRA: u32 = 2 << 5;
const FIN: u32 = 3 << 5 | 1 << 7;
const MAL: u32 = 3 << 5;
/// En un `MAL`, que es el final del bloque.
const ACABA: u32 = 1 << 7;

// Entradas de la tabla conjunta, que con una sola consulta da hasta tres literales o una copia entera, si los códigos
// de su largo y su distancia caben en el índice (Teseo también los junta); los bits extra de la distancia pueden quedar fuera. En 0..6, los
// bits que gasta (25 como mucho); en 6..10, dónde empiezan los extra de la distancia; en 10..14, cuántos son; en
// 14..29, la base de la distancia (cero si son literales); en 29..38, cuántos bytes salen; en 38..62, los literales.
/// No cabe: hay que ir por las otras tablas.
const SUELTO: u64 = 1 << 63;
/// Son literales, no una copia.
const LITERAL: u64 = 1 << 62;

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
/// Deja en `codigos` los de los símbolos que caben en ella, al revés, como se leen.
fn tabla(
    largos: &[u8],
    bits: u32,
    t: &mut [u32],
    otras: &mut Vec<u32>,
    codigos: &mut [u16],
    que: impl Fn(usize) -> u32,
) -> Result<(), Corrupto> {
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
        codigos[s] = c as u16;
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
    junta: Box<[u64; 1 << BITS_JUNTA]>,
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
            junta: Box::new([SUELTO; 1 << BITS_JUNTA]),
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
                if let Err(e) = tabla(&l, 7, &mut t, &mut vec![], &mut [0; 19], |s| (s as u32) << 16) {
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
        let (mut cl, mut cd) = ([0u16; 288], [0u16; 32]);
        tabla(lit, BITS_LIT, &mut self.lit[..], &mut self.lit2, &mut cl, |s| match s {
            0..256 => (s as u32) << 16,
            256 => FIN,
            _ => LARGOS.get(s - 257).copied().unwrap_or(MAL),
        })?;
        tabla(dist, BITS_DIST, &mut self.dist[..], &mut self.dist2, &mut cd, |s| DISTANCIAS.get(s).copied().unwrap_or(MAL))?;
        self.juntar(lit, dist, &cl, &cd);
        Ok(())
    }

    /// Rellena la tabla conjunta. Cada casilla se escribe una vez, más la primera limpieza.
    fn juntar(&mut self, lit: &[u8], dist: &[u8], cl: &[u16; 288], cd: &[u16; 32]) {
        const N: usize = 1 << BITS_JUNTA;
        let (uno, junta) = (&*self.lit, &mut *self.junta);
        junta.fill(SUELTO);
        for (s, &l) in lit.iter().enumerate().take(256).filter(|x| (1..=BITS_JUNTA as u8).contains(x.1)) {
            let l = l as u32;
            for i in (cl[s] as usize..N).step_by(1 << l) {
                // Detrás pueden caber enteros uno o dos literales más.
                let (mut k, mut cuantos, mut v) = (l, 1u64, s as u64);
                let b = uno[i >> k];
                if b & TIPO == 0 && k + (b & 31) <= BITS_JUNTA {
                    k += b & 31;
                    (cuantos, v) = (2, v | (b as u64 >> 16) << 8);
                    let c = uno[i >> k];
                    if c & TIPO == 0 && k + (c & 31) <= BITS_JUNTA {
                        k += c & 31;
                        (cuantos, v) = (3, v | (c as u64 >> 16) << 16);
                    }
                }
                junta[i] = LITERAL | k as u64 | cuantos << 29 | v << 38;
            }
        }
        // Las distancias que hay: código, bits y el resto de la entrada.
        let mut ds = [(0usize, 0u32, 0u64); 30];
        let mut n = 0;
        for (s, &l) in dist.iter().enumerate().take(30).filter(|x| *x.1 > 0) {
            let extra = DISTANCIAS[s] >> 8 & 31;
            let base = DISTANCIAS[s] >> 16;
            ds[n] = (cd[s] as usize, l as u32, (l as u32 + extra) as u64 | (extra as u64) << 10 | (base as u64) << 14);
            n += 1;
        }
        for (s, &l) in lit.iter().enumerate().skip(257).take(29).filter(|x| *x.1 > 0) {
            let (l, extra, base) = (l as u32, LARGOS[s - 257] >> 8 & 31, LARGOS[s - 257] >> 16);
            let k = l + extra;
            if k >= BITS_JUNTA {
                continue;
            }
            for v in 0..1usize << extra {
                let (c, sale) = (cl[s] as usize | v << l, (base as u64 + v as u64) << 29);
                for &(c2, l2, resto) in ds[..n].iter().filter(|d| k + d.1 <= BITS_JUNTA) {
                    let x = (resto + k as u64) | (((k + l2) as u64) << 6) | sale;
                    for i in (c | c2 << k..N).step_by(1 << (k + l2)) {
                        junta[i] = x;
                    }
                }
            }
        }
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
        const MJ: u64 = (1 << BITS_JUNTA) - 1;
        let (mut buf, mut n, mut p, mut w) = (self.buf, self.n, *pos, *q);
        let (lit, dist, junta) = (&*self.lit, &*self.dist, &*self.junta);
        if p + 16 > e.len() || w + MARGEN > s.len() {
            return Ok(false);
        }
        // Deja 64 bits de verdad en `buf`, aunque solo se cuenten de 56 en adelante.
        macro_rules! cargar {
            () => {
                buf |= carga(e, p) << n;
                p += ((63 - n) >> 3) as usize;
                n |= 56;
            };
        }
        cargar!();
        // De esos 64, entre dos cargas se gastan 48 como mucho: siempre quedan los 11 del índice siguiente, que se busca
        // sin esperar a que termine la carga ni la copia.
        let mut sig = junta[(buf & MJ) as usize];
        let r = loop {
            if p + 16 > e.len() || w + MARGEN > s.len() {
                break Ok(false);
            }
            let mut x = sig;
            macro_rules! literales {
                () => {
                    let c = &mut s[w..w + 3];
                    c[0] = ((x >> 38) as u8).into();
                    c[1] = ((x >> 46) as u8).into();
                    c[2] = ((x >> 54) as u8).into();
                    w += (x >> 29 & 3) as usize;
                    buf = buf.wrapping_shr(x as u32);
                    n -= x as u32 & 31;
                    x = junta[(buf & MJ) as usize];
                };
            }
            if x & LITERAL != 0 {
                literales!();
                if x & LITERAL != 0 {
                    literales!();
                    if x & LITERAL != 0 {
                        literales!();
                        if x & LITERAL != 0 {
                            literales!();
                            sig = x;
                            cargar!();
                            continue;
                        }
                    }
                }
                cargar!();
            }
            let (d, largo);
            if x & SUELTO == 0 {
                let extra = buf >> (x >> 6 & 15) & ((1 << (x >> 10 & 15)) - 1);
                d = (x >> 14 & 0x7fff) as usize + extra as usize;
                largo = (x >> 29 & 0x1ff) as usize;
                buf = buf.wrapping_shr(x as u32);
                n -= x as u32 & 63;
            } else {
                let mut x = lit[(buf & ML) as usize];
                if x & TIPO == OTRA {
                    x = self.lit2[(x >> 16) as usize + (buf >> BITS_LIT) as usize % (1 << (15 - BITS_LIT))];
                }
                if x & TIPO != BASE {
                    if x & TIPO != 0 && x & ACABA == 0 {
                        break Err(Corrupto);
                    }
                    buf >>= x & 31;
                    n -= x & 31;
                    if x & TIPO != 0 {
                        break Ok(true);
                    }
                    s[w] = ((x >> 16) as u8).into();
                    w += 1;
                    sig = junta[(buf & MJ) as usize];
                    cargar!();
                    continue;
                }
                largo = valor(x, buf);
                buf >>= x & 31;
                n -= x & 31;
                let mut y = dist[(buf & MD) as usize];
                if y & TIPO == OTRA {
                    y = self.dist2[(y >> 16) as usize + (buf >> BITS_DIST) as usize % (1 << (15 - BITS_DIST))];
                }
                if y & TIPO != BASE {
                    break Err(Corrupto);
                }
                d = valor(y, buf);
                buf >>= y & 31;
                n -= y & 31;
            }
            sig = junta[(buf & MJ) as usize];
            cargar!();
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
            let x = otra(self.lit[self.buf as usize % (1 << BITS_LIT)], &self.lit2, BITS_LIT);
            if x & 31 > self.n {
                return Ok(false);
            }
            match x & TIPO {
                0 => {
                    s[*q] = ((x >> 16) as u8).into();
                    *q += 1;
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
                _ if x & ACABA != 0 => {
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    struct Azar(u64);
    impl Azar {
        fn menor(&mut self, n: usize) -> usize {
            self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            ((self.0 >> 33) as usize) % n
        }
    }

    #[derive(Default)]
    struct Bits(Vec<u8>, usize);
    impl Bits {
        fn pon(&mut self, v: usize, k: usize) {
            for i in 0..k {
                if self.1.is_multiple_of(8) {
                    self.0.push(0);
                }
                *self.0.last_mut().unwrap() |= ((v >> i & 1) as u8) << (self.1 % 8);
                self.1 += 1;
            }
        }
    }

    /// Un código completo para los símbolos de `usa`: parte hojas al azar, más a menudo la última si `torcido`.
    fn codigo(z: &mut Azar, usa: &[usize], total: usize, torcido: bool) -> (Vec<u8>, Vec<usize>) {
        let mut hojas = vec![1u8, 1];
        while hojas.len() < usa.len() {
            let i = if torcido && z.menor(3) > 0 { hojas.len() - 1 } else { z.menor(hojas.len()) };
            // Con 15 bits no se puede partir más: se busca otra.
            let i = (0..hojas.len()).map(|k| (i + k) % hojas.len()).find(|&i| hojas[i] < 15).unwrap();
            hojas[i] += 1;
            hojas.push(hojas[i]);
        }
        let mut l = vec![0u8; total];
        for &s in usa {
            let i = z.menor(hojas.len());
            l[s] = hojas.swap_remove(i);
        }
        // Códigos canónicos, ya al revés.
        let (mut c, mut cod) = (0usize, vec![0; total]);
        for b in 1..16 {
            for s in 0..total {
                if l[s] == b {
                    cod[s] = c.reverse_bits() >> (usize::BITS - b as u32);
                    c += 1;
                }
            }
            c <<= 1;
        }
        (l, cod)
    }

    /// Un bloque con códigos al azar y lo que tiene que salir de él.
    fn bloque(z: &mut Azar, b: &mut Bits, sale: &mut Vec<u8>, ultimo: bool) {
        let cuales = |z: &mut Azar, de: usize, a: usize, n: usize| {
            let mut v: Vec<usize> = (de..a).collect();
            while v.len() > n {
                let i = z.menor(v.len());
                v.swap_remove(i);
            }
            v
        };
        let n = [2, 5, 40, 256][z.menor(4)];
        let lits = cuales(z, 0, 256, n);
        let n = [1, 4, 29][z.menor(3)];
        let largos = cuales(z, 257, 286, n);
        let n = [2, 6, 30][z.menor(3)];
        let dists = cuales(z, 0, 30, n);
        let usa: Vec<usize> = lits.iter().copied().chain([256]).chain(largos.iter().copied()).collect();
        let torcido = z.menor(2) == 0;
        let (ll, cl) = codigo(z, &usa, 286, torcido);
        let (ld, cd) = codigo(z, &dists, 30, torcido);
        b.pon(ultimo as usize | 2 << 1, 3);
        // Los largos de los códigos van con un código fijo de cuatro bits para 0..=15.
        b.pon(286 - 257, 5);
        b.pon(29, 5);
        b.pon(15, 4);
        for s in [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15] {
            b.pon(if s < 16 { 4 } else { 0 }, 3);
        }
        for &l in ll.iter().chain(&ld) {
            b.pon((l as usize).reverse_bits() >> (usize::BITS - 4), 4);
        }
        let copias = [0, 1, 5, 9][z.menor(4)];
        for _ in 0..z.menor(6000) {
            if z.menor(10) < copias {
                let (s, d) = (largos[z.menor(largos.len())], dists[z.menor(dists.len())]);
                let (x, y) = (LARGOS[s - 257], DISTANCIAS[d]);
                let (ex, ey) = ((x >> 8 & 31) as usize, (y >> 8 & 31) as usize);
                let (vx, vy) = (z.menor(1 << ex), z.menor(1 << ey));
                let (largo, lejos) = ((x >> 16) as usize + vx, (y >> 16) as usize + vy);
                if lejos <= sale.len() {
                    b.pon(cl[s], ll[s] as usize);
                    b.pon(vx, ex);
                    b.pon(cd[d], ld[d] as usize);
                    b.pon(vy, ey);
                    (0..largo).for_each(|_| sale.push(sale[sale.len() - lejos]));
                    continue;
                }
            }
            let s = lits[z.menor(lits.len())];
            b.pon(cl[s], ll[s] as usize);
            sale.push(s as u8);
        }
        b.pon(cl[256], ll[256] as usize);
    }

    fn inflar<T: Celda + Into<u16>>(e: &[u8], sitio: usize) -> Result<Vec<u16>, Corrupto> {
        let (mut s, mut q, mut pos) = (vec![T::default(); sitio + MARGEN], 0, 0);
        Inflador::new().avanzar(e, &mut pos, true, &mut s, &mut q)?;
        s.truncate(q);
        Ok(s.into_iter().map(Into::into).collect())
    }

    #[test]
    fn codigos_al_azar() {
        let mut z = Azar(7);
        for _ in 0..400 {
            let (mut b, mut sale) = (Bits::default(), vec![]);
            // Un bloque por llamada: `avanzar` para al final de cada uno.
            bloque(&mut z, &mut b, &mut sale, true);
            let espera: Vec<u16> = sale.iter().map(|&b| b as u16).collect();
            assert!(inflar::<u8>(&b.0, sale.len()).unwrap() == espera);
            assert!(inflar::<u16>(&b.0, sale.len()).unwrap() == espera);
            // Con datos cambiados puede salir cualquier cosa, pero la misma con las dos celdas y sin pánicos.
            for _ in 0..3 {
                let i = z.menor(b.0.len());
                b.0[i] ^= 1 << z.menor(8);
                let (x, y) = (inflar::<u8>(&b.0, 1 << 16), inflar::<u16>(&b.0, 1 << 16));
                assert_eq!(x.is_ok(), y.is_ok());
                assert!(x.is_err() || x.unwrap() == y.unwrap());
            }
        }
    }
}
