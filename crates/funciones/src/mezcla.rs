//! Tablas de claves pequeñas (identificadores, nodos): un programa tiene cientos de miles y el resumen de
//! la biblioteca, hecho para claves de fuera, se nota. Aquí quien elige las claves es el compilador, y
//! `TOPE_OPS` acota cuántas hay.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

pub type Tabla<K, V> = HashMap<K, V, BuildHasherDefault<Mezcla>>;

#[derive(Default)]
pub struct Mezcla(u64);

impl Mezcla {
    #[inline(always)]
    fn meter(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(23) ^ v).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

impl Hasher for Mezcla {
    #[inline(always)]
    fn finish(&self) -> u64 {
        // Los bits buenos de un producto son los de arriba, y la tabla mira los de abajo.
        self.0 ^ (self.0 >> 32)
    }
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&b| self.meter(b as u64));
    }
    #[inline(always)]
    fn write_u8(&mut self, v: u8) {
        self.meter(v as u64);
    }
    #[inline(always)]
    fn write_u32(&mut self, v: u32) {
        self.meter(v as u64);
    }
    #[inline(always)]
    fn write_u64(&mut self, v: u64) {
        self.meter(v);
    }
    #[inline(always)]
    fn write_usize(&mut self, v: usize) {
        self.meter(v as u64);
    }
    #[inline(always)]
    fn write_isize(&mut self, v: isize) {
        self.meter(v as u64);
    }
}
