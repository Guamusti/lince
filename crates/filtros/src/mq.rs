//! El decodificador aritmético MQ, común a JBIG2 (ITU T.88, anexo E) y JPEG 2000 (ITU T.800, anexo C).

/// (Qe, siguiente si sale el más probable, si sale el menos probable, si se intercambian).
#[rustfmt::skip]
const QE: [(u16, u8, u8, u8); 47] = [
    (0x5601,1,1,1),(0x3401,2,6,0),(0x1801,3,9,0),(0x0ac1,4,12,0),(0x0521,5,29,0),(0x0221,38,33,0),(0x5601,7,6,1),
    (0x5401,8,14,0),(0x4801,9,14,0),(0x3801,10,14,0),(0x3001,11,17,0),(0x2401,12,18,0),(0x1c01,13,20,0),
    (0x1601,29,21,0),(0x5601,15,14,1),(0x5401,16,14,0),(0x5101,17,15,0),(0x4801,18,16,0),(0x3801,19,17,0),
    (0x3401,20,18,0),(0x3001,21,19,0),(0x2801,22,19,0),(0x2401,23,20,0),(0x2201,24,21,0),(0x1c01,25,22,0),
    (0x1801,26,23,0),(0x1601,27,24,0),(0x1401,28,25,0),(0x1201,29,26,0),(0x1101,30,27,0),(0x0ac1,31,28,0),
    (0x09c1,32,29,0),(0x08a1,33,30,0),(0x0521,34,31,0),(0x0441,35,32,0),(0x02a1,36,33,0),(0x0221,37,34,0),
    (0x0141,38,35,0),(0x0111,39,36,0),(0x0085,40,37,0),(0x0049,41,38,0),(0x0025,42,39,0),(0x0015,43,40,0),
    (0x0009,44,41,0),(0x0005,45,42,0),(0x0001,45,43,0),(0x5601,46,46,0),
];

/// Estado de un contexto: índice en la tabla (por dos) y, en el bit bajo, el símbolo más probable.
pub type Ctx = u8;

/// Por estado con su símbolo: Qe, el estado tras el más probable y tras el menos probable.
const T: [(u32, u8, u8); 94] = {
    let mut t = [(0, 0, 0); 94];
    let mut i = 0;
    while i < 94 {
        let (q, m, l, s) = QE[i / 2];
        let mps = (i % 2) as u8;
        t[i] = (q as u32, m * 2 + mps, l * 2 + (mps ^ s));
        i += 1;
    }
    t
};

pub struct Mq<'a> {
    d: &'a [u8],
    p: usize,
    a: u32,
    c: u32,
    ct: u32,
}

impl<'a> Mq<'a> {
    pub fn new(d: &'a [u8]) -> Mq<'a> {
        let mut m = Mq { d, p: 0, a: 0x8000, c: 0, ct: 0 };
        m.c = (m.byte(0) as u32) << 16;
        m.entrar();
        m.c <<= 7;
        m.ct -= 7;
        m
    }

    /// Tras el final hay unos.
    #[inline]
    fn byte(&self, p: usize) -> u8 {
        self.d.get(p).copied().unwrap_or(0xff)
    }

    fn entrar(&mut self) {
        let sig = self.byte(self.p + 1) as u32;
        if self.byte(self.p) == 0xff {
            if sig > 0x8f {
                self.c += 0xff00;
                self.ct = 8;
            } else {
                self.p += 1;
                self.c += sig << 9;
                self.ct = 7;
            }
        } else {
            self.p += 1;
            self.c += sig << 8;
            self.ct = 8;
        }
    }

    /// Si hace rato que se acabaron los datos.
    pub fn agotado(&self) -> bool {
        self.p > self.d.len() + 1
    }

    #[inline]
    pub fn bit(&mut self, cx: &mut Ctx) -> u8 {
        let e = *cx;
        let (qe, mps, lps) = T[e as usize];
        self.a -= qe;
        let probable = if (self.c >> 16) < qe {
            // Con el subintervalo al revés, sale el otro.
            let r = self.a < qe;
            self.a = qe;
            r
        } else {
            self.c -= qe << 16;
            if self.a & 0x8000 != 0 {
                return e & 1;
            }
            self.a >= qe
        };
        *cx = if probable { mps } else { lps };
        // Renormalización de varios bits de golpe: `a` está siempre en 1..0x8000.
        let mut falta = self.a.leading_zeros() - 16;
        self.a <<= falta;
        if falta <= self.ct {
            self.c <<= falta;
            self.ct -= falta;
        } else {
            self.c <<= self.ct;
            falta -= self.ct;
            loop {
                self.entrar();
                if falta <= self.ct {
                    self.c <<= falta;
                    self.ct -= falta;
                    break;
                }
                self.c <<= self.ct;
                falta -= self.ct;
            }
        }
        if probable { e & 1 } else { 1 - (e & 1) }
    }

    /// Salta en O(1) hasta `max` bits seguidos que salgan 0 sin renormalizar bajo el mismo contexto `cx` (cuando MPS=0).
    /// Devuelve cuántos ceros se consumieron; bit a bit idéntico a llamar `bit(cx)` tantas veces.
    #[inline]
    pub fn saltar_ceros(&mut self, cx: &mut Ctx, max: usize) -> usize {
        let e = *cx;
        if e & 1 != 0 || max == 0 {
            return 0;
        }
        let qe = T[e as usize].0;
        let k_a = (self.a.saturating_sub(0x8000) / qe) as usize;
        let k_c = ((self.c >> 16) / qe) as usize;
        let k = max.min(k_a).min(k_c);
        if k > 0 {
            let d = (k as u32) * qe;
            self.a -= d;
            self.c -= d << 16;
        }
        k
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// La secuencia de prueba de T.88, H.2.
    #[test]
    fn secuencia_de_la_norma() {
        let d = [
            0x84, 0xc7, 0x3b, 0xfc, 0xe1, 0xa1, 0x43, 0x04, 0x02, 0x20, 0x00, 0x00, 0x41, 0x0d, 0xbb, 0x86, 0xf4, 0x31, 0x7f,
            0xff, 0x88, 0xff, 0x37, 0x47, 0x1a, 0xdb, 0x6a, 0xdf, 0xff, 0xac,
        ];
        let bien = [
            0x00, 0x02, 0x00, 0x51, 0x00, 0x00, 0x00, 0xc0, 0x03, 0x52, 0x87, 0x2a, 0xaa, 0xaa, 0xaa, 0xaa, 0x82, 0xc0, 0x20,
            0x00, 0xfc, 0xd7, 0x9e, 0xf6, 0xbf, 0x7f, 0xed, 0x90, 0x4f, 0x46, 0xa3, 0xbf,
        ];
        let mut m = Mq::new(&d);
        let mut cx = 0;
        let sal: Vec<u8> = (0..32).map(|_| (0..8).fold(0, |a, _| a << 1 | m.bit(&mut cx))).collect();
        assert_eq!(sal, bien);
    }

    #[test]
    fn renorm_multibit_como_bit_a_bit() {
        // Compara con la renormalización bit a bit sobre datos con muchos 0xFF y saltos largos.
        let mut d = Vec::with_capacity(512);
        let mut s = 0x9e37_79b9u32;
        for i in 0..512 {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            d.push(if i % 7 == 0 { 0xff } else { (s >> 24) as u8 });
        }
        let mut m = Mq::new(&d);
        let mut r = Mq::new(&d);
        let mut c1 = [0u8; 19];
        let mut c2 = [0u8; 19];
        for i in 0..4000usize {
            let k = i % 19;
            let b1 = m.bit(&mut c1[k]);
            // Referencia paso a paso sobre `r`.
            let e = c2[k];
            let (qe, mps, lps) = T[e as usize];
            r.a -= qe;
            let b2 = if (r.c >> 16) < qe {
                let p = r.a < qe;
                r.a = qe;
                c2[k] = if p { mps } else { lps };
                loop {
                    if r.ct == 0 {
                        r.entrar();
                    }
                    r.a <<= 1;
                    r.c <<= 1;
                    r.ct -= 1;
                    if r.a & 0x8000 != 0 {
                        break;
                    }
                }
                if p { e & 1 } else { 1 - (e & 1) }
            } else {
                r.c -= qe << 16;
                if r.a & 0x8000 != 0 {
                    e & 1
                } else {
                    let p = r.a >= qe;
                    c2[k] = if p { mps } else { lps };
                    loop {
                        if r.ct == 0 {
                            r.entrar();
                        }
                        r.a <<= 1;
                        r.c <<= 1;
                        r.ct -= 1;
                        if r.a & 0x8000 != 0 {
                            break;
                        }
                    }
                    if p { e & 1 } else { 1 - (e & 1) }
                }
            };
            assert_eq!(b1, b2, "bit {i}");
            assert_eq!((m.a, m.c, m.ct, m.p), (r.a, r.c, r.ct, r.p), "estado en bit {i}");
        }
    }

    #[test]
    fn saltar_ceros_igual_que_bit_a_bit() {
        let mut d = Vec::with_capacity(256);
        let mut s = 0x1357_9bdfu32;
        for i in 0..256 {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            d.push(if i % 5 == 0 { 0xff } else { (s >> 24) as u8 });
        }
        let mut m1 = Mq::new(&d);
        let mut m2 = Mq::new(&d);
        let mut cx1: Ctx = 44 * 2; // Qe muy pequeño, MPS=0 -> tiradas largas
        let mut cx2 = cx1;
        let mut hechos = 0;
        let mut saltados_total = 0;
        while hechos < 10_000 {
            let k = m1.saltar_ceros(&mut cx1, 10_000 - hechos);
            saltados_total += k;
            for _ in 0..k {
                assert_eq!(m2.bit(&mut cx2), 0);
            }
            hechos += k;
            if hechos < 10_000 {
                let b1 = m1.bit(&mut cx1);
                let b2 = m2.bit(&mut cx2);
                assert_eq!(b1, b2, "bit {hechos}");
                hechos += 1;
            }
            assert_eq!((m1.a, m1.c, m1.ct, m1.p, cx1), (m2.a, m2.c, m2.ct, m2.p, cx2));
        }
        assert!(saltados_total > 100, "esperaba saltos largos, tuvo {saltados_total}");
    }
}
