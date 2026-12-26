//! Subconjunto de instrucciones TrueType para compuestos que construyen sus trazos
//! mediante el programa del glifo. Usamos una rejilla de una unidad de diseño por
//! píxel virtual, independiente del zoom. Si falta una operación se descarta todo
//! el ajuste, sin alterar los puntos originales.

use super::{Forma, TrueType};
use std::collections::HashMap;
use std::ops::Range;

pub(super) type Funciones = HashMap<i32, Range<usize>>;

fn leer<'a>(datos: &'a [u8], i: &mut usize) -> Option<(u8, &'a [u8])> {
    let op = *datos.get(*i)?;
    *i += 1;
    let n = match op {
        0x40 | 0x41 => {
            *i += 1;
            *datos.get(*i - 1)? as usize
        }
        0xb0..=0xbf => (op as usize & 7) + 1,
        _ => 0,
    };
    let inicio = *i;
    *i += if matches!(op, 0x41 | 0xb8..=0xbf) { n * 2 } else { n };
    Some((op, datos.get(inicio..*i)?))
}

fn apilar(p: &mut Vec<i32>, op: u8, d: &[u8]) -> Option<()> {
    if matches!(op, 0x41 | 0xb8..=0xbf) {
        p.extend(d.as_chunks::<2>().0.iter().map(|&v| i16::from_be_bytes(v) as i32));
    } else {
        p.extend(d.iter().map(|&v| v as i32));
    }
    (p.len() <= 4096).then_some(())
}

fn definir(d: &[u8]) -> Option<Funciones> {
    if d.len() > 1 << 20 {
        return None;
    }
    let mut funciones = HashMap::new();
    let mut p = Vec::new();
    let mut i = 0;
    while i < d.len() {
        let (op, v) = leer(d, &mut i)?;
        match op {
            0x40 | 0x41 | 0xb0..=0xbf => apilar(&mut p, op, v)?,
            0x2c if funciones.len() < 4096 => {
                let inicio = i;
                while leer(d, &mut i)?.0 != 0x2d {}
                funciones.insert(p.pop()?, inicio..i - 1);
            }
            _ => return None,
        }
    }
    Some(funciones)
}

struct Maquina<'a> {
    programa: &'a [u8],
    funciones: &'a Funciones,
    originales: &'a Forma,
    puntos: Vec<[f64; 2]>,
    tocados: Vec<[bool; 2]>,
    cvt: Vec<i32>,
    memoria: Vec<i32>,
    pila: Vec<i32>,
    eje: usize,
    r: [usize; 3],
    pasos: usize,
    em: i32,
}

pub(super) fn ajustar(f: &TrueType, codigo: &[u8], forma: &mut Forma) -> Option<()> {
    let programa = f.tabla(b"fpgm")?;
    let funciones = f.funciones.get_or_init(|| definir(programa)).as_ref()?;
    let tabla = f.tabla(b"cvt ")?;
    if tabla.len() > 32768 || forma.puntos.is_empty() {
        return None;
    }
    let mut m = Maquina {
        programa,
        funciones,
        originales: forma,
        puntos: forma.puntos.clone(),
        tocados: vec![[false; 2]; forma.puntos.len()],
        cvt: tabla
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&v| i16::from_be_bytes(v) as i32 * 64)
            .collect(),
        memoria: vec![0; 4096],
        pila: Vec::new(),
        eje: 0,
        r: [0; 3],
        pasos: 65536,
        em: f.em as i32,
    };
    if let Some(prep) = f.tabla(b"prep") {
        m.ejecutar(prep, 0)?;
        m.pila.clear();
        m.eje = 0;
        m.r = [0; 3];
    }
    m.ejecutar(codigo, 0)?;
    forma.puntos = m.puntos;
    Some(())
}

impl Maquina<'_> {
    fn coord(&self, i: usize, original: bool) -> Option<f64> {
        Some(
            if original {
                self.originales.puntos.get(i)?
            } else {
                self.puntos.get(i)?
            }[self.eje],
        )
    }

    fn mover(&mut self, i: usize, v: f64) -> Option<()> {
        if !(-65536.0..=65536.0).contains(&v) {
            return None;
        }
        self.puntos.get_mut(i)?[self.eje] = v;
        self.tocados[i][self.eje] = true;
        Some(())
    }

    fn interpolar(&mut self, i: usize, a: usize, b: usize, limitar: bool) -> Option<()> {
        let x = self.coord(i, true)?;
        let (u, v) = (self.coord(a, true)?, self.coord(b, true)?);
        let (du, dv) = (self.coord(a, false)? - u, self.coord(b, false)? - v);
        let t = if u == v {
            if x > u { 1.0 } else { 0.0 }
        } else {
            (x - u) / (v - u)
        };
        let t = if limitar { t.clamp(0.0, 1.0) } else { t };
        self.mover(i, x + du + (dv - du) * t)?;
        self.tocados[i][self.eje] = !limitar;
        Some(())
    }

    fn interpolar_contornos(&mut self) -> Option<()> {
        self.pasos = self.pasos.checked_sub(self.puntos.len())?;
        let mut inicio = 0;
        for &fin in &self.originales.fines {
            let primero = (inicio..=fin).find(|&i| self.tocados[i][self.eje]);
            if let Some(primero) = primero {
                let mut a = primero;
                let siguiente = |i| if i == fin { inicio } else { i + 1 };
                loop {
                    let mut b = siguiente(a);
                    while !self.tocados[b][self.eje] {
                        b = siguiente(b);
                    }
                    let mut i = siguiente(a);
                    while i != b {
                        self.interpolar(i, a, b, true)?;
                        i = siguiente(i);
                    }
                    if b == primero {
                        break;
                    }
                    a = b;
                }
            }
            inicio = fin + 1;
        }
        Some(())
    }

    fn ejecutar(&mut self, d: &[u8], nivel: usize) -> Option<()> {
        if nivel > 16 {
            return None;
        }
        let mut i = 0;
        while i < d.len() {
            self.pasos = self.pasos.checked_sub(1)?;
            let (op, v) = leer(d, &mut i)?;
            let p = &mut self.pila;
            if p.len() > 4096 {
                return None;
            }
            match op {
                0x00 | 0x01 => self.eje = 1 - op as usize,
                0x10..=0x12 => self.r[(op - 0x10) as usize] = p.pop()? as usize,
                0x1a | 0x1d | 0x85 | 0x8d => {
                    p.pop()?;
                }
                0x20 => p.push(*p.last()?),
                0x21 => {
                    p.pop()?;
                }
                0x23 | 0x8a => {
                    let j = p.len().checked_sub(if op == 0x23 { 2 } else { 3 })?;
                    p[j..].rotate_left(1);
                }
                0x25 => {
                    let n = p.pop()? as usize;
                    p.push(*p.get(p.len().checked_sub(n)?)?);
                }
                0x2b => {
                    let rango = self.funciones.get(&p.pop()?)?.clone();
                    self.ejecutar(self.programa.get(rango)?, nivel + 1)?;
                }
                0x30 | 0x31 => {
                    let eje = self.eje;
                    self.eje = 1 - (op & 1) as usize;
                    self.interpolar_contornos()?;
                    self.eje = eje;
                }
                0x38 => {
                    let delta = p.pop()? as f64 / 64.0;
                    let k = p.pop()? as usize;
                    self.mover(k, self.coord(k, false)? + delta)?;
                }
                0x39 => {
                    let k = p.pop()? as usize;
                    self.interpolar(k, self.r[1], self.r[2], false)?;
                }
                0x3a..=0x3c => {
                    let delta = if op == 0x3c { 0.0 } else { p.pop()? as f64 / 64.0 };
                    let k = p.pop()? as usize;
                    self.mover(k, self.coord(self.r[0], false)? + delta)?;
                    if op != 0x3c {
                        self.r[1] = self.r[0];
                        self.r[2] = k;
                        if op == 0x3b {
                            self.r[0] = k;
                        }
                    }
                }
                0x3e => {
                    let x = *self.cvt.get(p.pop()? as usize)?;
                    let k = p.pop()? as usize;
                    self.mover(k, x as f64 / 64.0)?;
                    self.r[0] = k;
                    self.r[1] = k;
                }
                0x40 | 0x41 | 0xb0..=0xbf => apilar(p, op, v)?,
                0x42 | 0x44 | 0x70 => {
                    let x = p.pop()?;
                    let k = p.pop()? as usize;
                    let tabla = if op == 0x42 { &mut self.memoria } else { &mut self.cvt };
                    *tabla.get_mut(k)? = if op == 0x70 { x.checked_mul(64)? } else { x };
                }
                0x43 | 0x45 => {
                    let k = p.pop()? as usize;
                    p.push(*(if op == 0x43 { &self.memoria } else { &self.cvt }).get(k)?);
                }
                0x46 | 0x47 => {
                    let k = p.pop()? as usize;
                    let x = self.coord(k, op == 0x47)?;
                    self.pila.push((x * 64.0).round() as i32);
                }
                0x48 => {
                    let x = p.pop()?;
                    let k = p.pop()? as usize;
                    self.mover(k, x as f64 / 64.0)?;
                }
                0x4b => p.push(self.em),
                0x50..=0x55 | 0x60..=0x63 => {
                    let b = p.pop()?;
                    let a = p.pop()?;
                    p.push(match op {
                        0x50 => (a < b) as i32,
                        0x51 => (a <= b) as i32,
                        0x52 => (a > b) as i32,
                        0x53 => (a >= b) as i32,
                        0x54 => (a == b) as i32,
                        0x55 => (a != b) as i32,
                        0x60 => a.checked_add(b)?,
                        0x61 => a.checked_sub(b)?,
                        0x62 => i32::try_from((a as i64 * 64).checked_div(b as i64)?).ok()?,
                        _ => i32::try_from((a as i64 * b as i64 + 32) >> 6).ok()?,
                    });
                }
                0x56 | 0x68 => {
                    let x = (p.pop()? as f64 / 64.0).round() as i32;
                    p.push(if op == 0x56 { x & 1 } else { x.checked_mul(64)? });
                }
                0x58 | 0x1b => {
                    if op == 0x58 && p.pop()? != 0 {
                        continue;
                    }
                    let mut prof = 0;
                    loop {
                        self.pasos = self.pasos.checked_sub(1)?;
                        match leer(d, &mut i)?.0 {
                            0x58 => prof += 1,
                            0x59 if prof == 0 => break,
                            0x1b if prof == 0 && op == 0x58 => break,
                            0x59 => prof -= 1,
                            _ => {}
                        }
                    }
                }
                0x59 => {}
                0x65 => {
                    let x = p.pop()?;
                    p.push(x.checked_neg()?);
                }
                _ => return None,
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use std::sync::OnceLock;

    fn fuente(programa: &[u8]) -> TrueType {
        let mut d = programa.to_vec();
        d.extend([0, 10]);
        TrueType {
            d,
            tablas: HashMap::from([(*b"fpgm", (0, programa.len())), (*b"cvt ", (programa.len(), 2))]),
            cartas: vec![],
            n: 1,
            em: 1000.0,
            loca_larga: false,
            metricas: 0,
            funciones: OnceLock::new(),
            nombres: OnceLock::new(),
        }
    }

    fn forma() -> Forma {
        Forma {
            puntos: vec![[0.0, 1.0], [5.0, 4.0], [10.0, 2.0]],
            banderas: vec![1; 3],
            fines: vec![2],
        }
    }

    #[test]
    fn mueve_extremos_e_interpola_el_punto_interior() {
        // La función 7 coloca el punto 0 en CVT[0] y el 2 a dos unidades de él.
        let f = fuente(&[0xb0, 7, 0x2c, 0xb1, 0, 0, 0x3e, 0xb1, 2, 128, 0x3a, 0x2d]);
        let mut g = forma();
        ajustar(&f, &[0xb0, 7, 0x2b, 0x31], &mut g).expect("CALL e IUP");
        assert_eq!(g.puntos, [[10.0, 1.0], [11.0, 4.0], [12.0, 2.0]]);
    }

    #[test]
    fn un_fallo_no_deja_el_contorno_a_medias() {
        // Función 0 recursiva. Se prueban también una pila vacía y operandos truncados.
        let f = fuente(&[0xb0, 0, 0x2c, 0xb0, 0, 0x2b, 0x2d]);
        for fin in [&[0xb0, 0, 0x2b][..], &[0x21], &[0xb8, 1], &[0xff], &[0xb1, 28, 0, 0x48]] {
            let mut codigo = vec![0xb1, 0, 0, 0x3e];
            codigo.extend(fin);
            let mut g = forma();
            assert!(ajustar(&f, &codigo, &mut g).is_none());
            assert_eq!(g.puntos, forma().puntos);
        }
    }
}
