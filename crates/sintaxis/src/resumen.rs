//! Las primitivas que piden los PDFs cifrados: MD5, SHA-2, RC4 y AES. Solo para leer documentos: no
//! están escritas para resistir ataques de canal lateral.

pub fn md5(d: &[u8]) -> [u8; 16] {
    const S: [[u32; 4]; 4] = [[7, 12, 17, 22], [5, 9, 14, 20], [4, 11, 16, 23], [6, 10, 15, 21]];
    let k: [u32; 64] = std::array::from_fn(|i| ((i as f64 + 1.0).sin().abs() * 4294967296.0) as u32);
    let mut h = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut m = d.to_vec();
    m.push(0x80);
    m.resize(relleno(d.len(), 64, 8), 0);
    m.extend((d.len() as u64 * 8).to_le_bytes());
    for b in m.as_chunks::<64>().0 {
        let w: [u32; 16] = std::array::from_fn(|i| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]));
        let [mut a, mut b, mut c, mut e] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => (b & c | !b & e, i),
                1 => (e & b | !e & c, (5 * i + 1) % 16),
                2 => (b ^ c ^ e, (3 * i + 5) % 16),
                _ => (c ^ (b | !e), 7 * i % 16),
            };
            let x = a.wrapping_add(f).wrapping_add(k[i]).wrapping_add(w[g]);
            (a, e, c, b) = (e, c, b, b.wrapping_add(x.rotate_left(S[i / 16][i % 4])));
        }
        for (h, v) in h.iter_mut().zip([a, b, c, e]) {
            *h = h.wrapping_add(v);
        }
    }
    let mut s = [0; 16];
    s.as_chunks_mut::<4>().0.iter_mut().zip(h).for_each(|(s, h)| *s = h.to_le_bytes());
    s
}

/// Bytes del mensaje con su relleno, sin contar la longitud del final (de `l` bytes).
fn relleno(n: usize, bloque: usize, l: usize) -> usize {
    (n + 1 + l).next_multiple_of(bloque) - l
}

/// Las primeras fracciones de raíces de primos, con las que se definen las constantes de SHA-2.
fn primos() -> impl Iterator<Item = u64> {
    (2u64..).filter(|n| (2..*n).take_while(|d| d * d <= *n).all(|d| !n.is_multiple_of(d)))
}

/// Los 64 primeros bits de la parte fraccionaria de la raíz de `p` de índice `k` (2 o 3).
fn fraccion(p: u64, k: u32) -> u64 {
    // El mayor r con r^k ≤ p·2^(64k), bit a bit con enteros de 256 bits.
    let mut r: u128 = 0;
    for b in (0..68).rev() {
        let x = r | 1 << b;
        if menor_igual(x, k, p) {
            r = x;
        }
    }
    r as u64
}

/// Si x^k ≤ p·2^(64k), con x < 2^68.
fn menor_igual(x: u128, k: u32, p: u64) -> bool {
    let mut v = vec![1u64];
    for _ in 0..k {
        let (a, b) = (x as u64, (x >> 64) as u64);
        let mut s = vec![0u64; v.len() + 2];
        for (i, &d) in v.iter().enumerate() {
            let mut lleva = 0u128;
            for (j, m) in [a, b].into_iter().enumerate() {
                let t = d as u128 * m as u128 + s[i + j] as u128 + lleva;
                s[i + j] = t as u64;
                lleva = t >> 64;
            }
            s[i + 2..].iter_mut().next().map(|q| *q = q.wrapping_add(lleva as u64)).unwrap_or(());
        }
        v = s;
    }
    let mut tope = vec![0u64; v.len().max(k as usize + 1)];
    tope[k as usize] = p;
    v.resize(tope.len(), 0);
    v.iter().rev().cmp(tope.iter().rev()).is_le()
}

macro_rules! sha2 {
    ($bloque:ident, $t:ty, $rondas:literal, $bytes:literal, $baja:literal, $s0:expr, $s1:expr, $z0:expr, $z1:expr) => {
        fn $bloque(d: &[u8], mut h: [$t; 8]) -> [$t; 8] {
            static K: std::sync::OnceLock<Vec<$t>> = std::sync::OnceLock::new();
            let k = K.get_or_init(|| primos().take($rondas).map(|p| (fraccion(p, 3) >> $baja) as $t).collect());
            let mut m = d.to_vec();
            m.push(0x80);
            m.resize(relleno(d.len(), 16 * $bytes, 2 * $bytes), 0);
            m.resize(m.len() + 2 * $bytes - 8, 0);
            m.extend((d.len() as u64 * 8).to_be_bytes());
            for b in m.chunks_exact(16 * $bytes) {
                let mut w = [0 as $t; $rondas];
                for (w, c) in w.iter_mut().zip(b.as_chunks::<$bytes>().0) {
                    *w = <$t>::from_be_bytes(*c);
                }
                for i in 16..$rondas {
                    let (z0, z1) = ($z0(w[i - 15]), $z1(w[i - 2]));
                    w[i] = w[i - 16].wrapping_add(z0).wrapping_add(w[i - 7]).wrapping_add(z1);
                }
                let mut v = h;
                for i in 0..$rondas {
                    let ch = v[4] & v[5] ^ !v[4] & v[6];
                    let t1 = v[7].wrapping_add($s1(v[4])).wrapping_add(ch).wrapping_add(k[i]).wrapping_add(w[i]);
                    let maj = v[0] & v[1] ^ v[0] & v[2] ^ v[1] & v[2];
                    let t2 = $s0(v[0]).wrapping_add(maj);
                    v.rotate_right(1);
                    v[4] = v[4].wrapping_add(t1);
                    v[0] = t1.wrapping_add(t2);
                }
                h.iter_mut().zip(v).for_each(|(h, v)| *h = h.wrapping_add(v));
            }
            h
        }
    };
}

sha2!(
    bloques32,
    u32,
    64,
    4,
    32,
    |x: u32| x.rotate_right(2) ^ x.rotate_right(13) ^ x.rotate_right(22),
    |x: u32| x.rotate_right(6) ^ x.rotate_right(11) ^ x.rotate_right(25),
    |x: u32| x.rotate_right(7) ^ x.rotate_right(18) ^ x >> 3,
    |x: u32| x.rotate_right(17) ^ x.rotate_right(19) ^ x >> 10
);
sha2!(
    bloques64,
    u64,
    80,
    8,
    0,
    |x: u64| x.rotate_right(28) ^ x.rotate_right(34) ^ x.rotate_right(39),
    |x: u64| x.rotate_right(14) ^ x.rotate_right(18) ^ x.rotate_right(41),
    |x: u64| x.rotate_right(1) ^ x.rotate_right(8) ^ x >> 7,
    |x: u64| x.rotate_right(19) ^ x.rotate_right(61) ^ x >> 6
);

fn raices(salta: usize) -> [u64; 8] {
    let mut p = primos().skip(salta);
    std::array::from_fn(|_| p.next().map_or(0, |p| fraccion(p, 2)))
}

pub fn sha256(d: &[u8]) -> [u8; 32] {
    let h = bloques32(d, raices(0).map(|r| (r >> 32) as u32));
    let mut s = [0; 32];
    s.as_chunks_mut::<4>().0.iter_mut().zip(h).for_each(|(s, h)| *s = h.to_be_bytes());
    s
}

fn sha512_con(d: &[u8], h: [u64; 8]) -> [u8; 64] {
    let mut s = [0; 64];
    s.as_chunks_mut::<8>().0.iter_mut().zip(bloques64(d, h)).for_each(|(s, h)| *s = h.to_be_bytes());
    s
}

pub fn sha512(d: &[u8]) -> Vec<u8> {
    sha512_con(d, raices(0)).to_vec()
}

pub fn sha384(d: &[u8]) -> Vec<u8> {
    sha512_con(d, raices(8))[..48].to_vec()
}

/// RC4, que cifra y descifra igual.
#[derive(Clone)]
pub struct Rc4 {
    s: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    pub fn new(clave: &[u8]) -> Rc4 {
        let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(s[i]).wrapping_add(if clave.is_empty() { 0 } else { clave[i % clave.len()] });
            s.swap(i, j as usize);
        }
        Rc4 { s, i: 0, j: 0 }
    }

    pub fn aplicar(&mut self, d: &mut [u8]) {
        for b in d {
            self.i = self.i.wrapping_add(1);
            let a = self.s[self.i as usize];
            self.j = self.j.wrapping_add(a);
            let c = self.s[self.j as usize];
            (self.s[self.i as usize], self.s[self.j as usize]) = (c, a);
            *b ^= self.s[a.wrapping_add(c) as usize];
        }
    }
}

/// Tablas de AES, calculadas a partir de su definición.
struct Cajas {
    s: [u8; 256],
    inv: [u8; 256],
    /// Producto por 9, 11, 13 y 14 en GF(2^8).
    por: [[u8; 256]; 4],
}

fn doble(x: u8) -> u8 {
    x << 1 ^ if x & 0x80 != 0 { 0x1b } else { 0 }
}

fn producto(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0;
    while b != 0 {
        if b & 1 != 0 {
            p ^= a;
        }
        a = doble(a);
        b >>= 1;
    }
    p
}

fn cajas() -> &'static Cajas {
    static C: std::sync::OnceLock<Cajas> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        let mut s = [0u8; 256];
        let mut inv = [0u8; 256];
        for x in 0..=255u8 {
            let i = (0..=255u8).find(|&y| producto(x, y) == 1).unwrap_or(0);
            let v = i ^ i.rotate_left(1) ^ i.rotate_left(2) ^ i.rotate_left(3) ^ i.rotate_left(4) ^ 0x63;
            s[x as usize] = v;
            inv[v as usize] = x;
        }
        Cajas { s, inv, por: [9, 11, 13, 14].map(|k| std::array::from_fn(|x| producto(x as u8, k))) }
    })
}

#[derive(Clone)]
pub struct Aes {
    rondas: Vec<[u8; 16]>,
}

impl Aes {
    /// Clave de 16 o 32 bytes.
    pub fn new(clave: &[u8]) -> Aes {
        let c = cajas();
        let nk = clave.len() / 4;
        let mut w: Vec<[u8; 4]> = clave.as_chunks::<4>().0.to_vec();
        let mut rc = 1u8;
        for i in nk..4 * (nk + 7) {
            let mut t = w[i - 1];
            if i % nk == 0 {
                t.rotate_left(1);
                t = t.map(|b| c.s[b as usize]);
                t[0] ^= rc;
                rc = doble(rc);
            } else if nk > 6 && i % nk == 4 {
                t = t.map(|b| c.s[b as usize]);
            }
            let a = w[i - nk];
            w.push(std::array::from_fn(|k| a[k] ^ t[k]));
        }
        Aes { rondas: w.as_chunks::<4>().0.iter().map(|r| std::array::from_fn(|i| r[i / 4][i % 4])).collect() }
    }

    fn descifrar_bloque(&self, b: &mut [u8; 16]) {
        let c = cajas();
        let n = self.rondas.len() - 1;
        let suma = |b: &mut [u8; 16], k: &[u8; 16]| b.iter_mut().zip(k).for_each(|(b, k)| *b ^= k);
        suma(b, &self.rondas[n]);
        for r in (0..n).rev() {
            // Filas y sustitución, al revés.
            let a = *b;
            *b = std::array::from_fn(|i| c.inv[a[(i + 16 - 4 * (i % 4)) % 16] as usize]);
            suma(b, &self.rondas[r]);
            if r > 0 {
                for q in b.as_chunks_mut::<4>().0 {
                    let a = *q;
                    let [p9, p11, p13, p14] = &c.por;
                    let m = |i: usize| a[i % 4] as usize;
                    *q = std::array::from_fn(|i| p14[m(i)] ^ p11[m(i + 1)] ^ p13[m(i + 2)] ^ p9[m(i + 3)]);
                }
            }
        }
    }

    fn cifrar_bloque(&self, b: &mut [u8; 16]) {
        let c = cajas();
        let n = self.rondas.len() - 1;
        let suma = |b: &mut [u8; 16], k: &[u8; 16]| b.iter_mut().zip(k).for_each(|(b, k)| *b ^= k);
        suma(b, &self.rondas[0]);
        for (r, k) in self.rondas.iter().enumerate().skip(1) {
            let a = *b;
            *b = std::array::from_fn(|i| c.s[a[(i + 4 * (i % 4)) % 16] as usize]);
            if r < n {
                for q in b.as_chunks_mut::<4>().0 {
                    let a = *q;
                    *q = std::array::from_fn(|i| {
                        let (x, y) = (a[i], a[(i + 1) % 4]);
                        doble(x) ^ doble(y) ^ y ^ a[(i + 2) % 4] ^ a[(i + 3) % 4]
                    });
                }
            }
            suma(b, k);
        }
    }

    /// CBC. `iv` queda listo para seguir con los bloques siguientes.
    pub fn descifrar(&self, iv: &mut [u8; 16], d: &mut [u8]) {
        for b in d.as_chunks_mut::<16>().0 {
            let c = *b;
            self.descifrar_bloque(b);
            b.iter_mut().zip(*iv).for_each(|(b, v)| *b ^= v);
            *iv = c;
        }
    }

    pub fn cifrar(&self, mut iv: [u8; 16], d: &mut [u8]) {
        for b in d.as_chunks_mut::<16>().0 {
            b.iter_mut().zip(iv).for_each(|(b, v)| *b ^= v);
            self.cifrar_bloque(b);
            iv = *b;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hexa(d: &[u8]) -> String {
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn resumenes() {
        assert_eq!(hexa(&md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hexa(&md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        for n in [55, 56, 63, 64, 65, 119, 120] {
            assert_eq!(md5(&vec![b'a'; n]).len(), 16);
        }
        assert_eq!(hexa(&md5(&[b'a'; 64])), "014842d480b571495a4a0363793f7367");
        assert_eq!(hexa(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            hexa(&sha384(b"abc")),
            "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed8086072ba1e7cc2358baeca134c825a7"
        );
        assert!(hexa(&sha512(b"abc")).starts_with("ddaf35a193617abacc417349ae204131"));
    }

    #[test]
    fn cifras() {
        let mut d = *b"Plaintext";
        Rc4::new(b"Key").aplicar(&mut d);
        assert_eq!(hexa(&d), "bbf316e8d940af0ad3");
        // FIPS 197, apéndices C.1 y C.3
        let clave: Vec<u8> = (0..32).collect();
        let claro: Vec<u8> = (0..16).map(|i| i * 0x11).collect();
        for (n, bien) in [(16, "69c4e0d86a7b0430d8cdb78070b4c55a"), (32, "8ea2b7ca516745bfeafc49904b496089")] {
            let a = Aes::new(&clave[..n]);
            let mut b = claro.clone();
            a.cifrar([0; 16], &mut b);
            assert_eq!(hexa(&b), bien);
            a.descifrar(&mut [0; 16], &mut b);
            assert_eq!(b, claro);
        }
    }
}
