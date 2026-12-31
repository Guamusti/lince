//! Lectura byte a byte con búfer sobre cualquier [`Origen`], llevando la posición absoluta.

use filtros::Origen;

use crate::Resultado;

const TAM: usize = 64 * 1024;

/// Búfer de lectura secuencial con un byte de vista adelantada.
pub struct Lector<O: Origen> {
    origen: O,
    buf: Box<[u8]>,
    ini: usize,
    fin: usize,
    /// Posición absoluta del byte `buf[0]`.
    base: u64,
    agotado: bool,
}

impl<O: Origen> Lector<O> {
    /// `base` es la posición absoluta del primer byte que dará el origen (0 en un stream).
    pub fn new(origen: O, base: u64) -> Self {
        Self::con_capacidad(origen, base, TAM)
    }

    /// Con un búfer de `tam` bytes: pequeño para objetos sueltos, grande para streams.
    pub fn con_capacidad(origen: O, base: u64, tam: usize) -> Self {
        Self { origen, buf: vec![0u8; tam.max(16)].into_boxed_slice(), ini: 0, fin: 0, base, agotado: false }
    }

    /// Con un búfer ya reservado (para reutilizarlo de un objeto a otro sin pedir memoria).
    pub fn con_bufer(origen: O, base: u64, buf: Box<[u8]>) -> Self {
        let buf = if buf.is_empty() { vec![0u8; 16].into_boxed_slice() } else { buf };
        Self { origen, buf, ini: 0, fin: 0, base, agotado: false }
    }

    /// Devuelve el búfer para reutilizarlo.
    pub fn soltar_bufer(self) -> Box<[u8]> {
        self.buf
    }

    /// Devuelve el origen.
    pub fn soltar_origen(self) -> O {
        self.origen
    }

    /// El origen del que se lee.
    pub fn origen(&self) -> &O {
        &self.origen
    }

    /// Posición absoluta del próximo byte.
    #[inline]
    pub fn posicion(&self) -> u64 {
        self.base + self.ini as u64
    }

    #[cold]
    fn rellenar(&mut self) -> Resultado<bool> {
        if self.agotado {
            return Ok(false);
        }
        self.base += self.fin as u64;
        self.ini = 0;
        self.fin = 0;
        while self.fin == 0 {
            let n = self.origen.leer(&mut self.buf)?;
            if n == 0 {
                self.agotado = true;
                return Ok(false);
            }
            self.fin = n;
        }
        Ok(true)
    }

    /// El próximo byte sin consumirlo.
    #[inline]
    pub fn mirar(&mut self) -> Resultado<Option<u8>> {
        if self.ini < self.fin {
            return Ok(Some(self.buf[self.ini]));
        }
        if self.rellenar()? { Ok(Some(self.buf[self.ini])) } else { Ok(None) }
    }

    /// Consume el byte que se acaba de mirar.
    #[inline]
    pub fn avanzar(&mut self) {
        debug_assert!(self.ini < self.fin);
        self.ini += 1;
    }

    /// Consume y devuelve el próximo byte.
    #[inline]
    pub fn siguiente(&mut self) -> Resultado<Option<u8>> {
        let b = self.mirar()?;
        if b.is_some() {
            self.ini += 1;
        }
        Ok(b)
    }

    /// Llena `buf` todo lo posible y dice cuántos bytes puso (menos solo al final).
    pub fn leer_exacto(&mut self, buf: &mut [u8]) -> Resultado<usize> {
        let mut n = 0;
        while n < buf.len() {
            if self.ini == self.fin && !self.rellenar()? {
                break;
            }
            let k = (buf.len() - n).min(self.fin - self.ini);
            buf[n..n + k].copy_from_slice(&self.buf[self.ini..self.ini + k]);
            self.ini += k;
            n += k;
        }
        Ok(n)
    }

    /// Los bytes que quedan en el búfer, sin pedir más al origen (para rutas rápidas del lexer).
    #[inline]
    pub fn ventana(&self) -> &[u8] {
        &self.buf[self.ini..self.fin]
    }

    /// Consume `n` bytes de la ventana.
    #[inline]
    pub fn consumir(&mut self, n: usize) {
        debug_assert!(self.ini + n <= self.fin);
        self.ini += n;
    }

    /// Devuelve `datos` al frente del búfer para volver a leerlos a continuación.
    pub fn devolver(&mut self, datos: &[u8]) {
        if datos.is_empty() {
            return;
        }
        let resto = self.fin - self.ini;
        let total = datos.len() + resto;
        if total <= self.buf.len() {
            self.buf.copy_within(self.ini..self.fin, datos.len());
            self.buf[..datos.len()].copy_from_slice(datos);
        } else {
            let mut nuevo = vec![0u8; total.max(TAM)].into_boxed_slice();
            nuevo[..datos.len()].copy_from_slice(datos);
            nuevo[datos.len()..total].copy_from_slice(&self.buf[self.ini..self.fin]);
            self.buf = nuevo;
        }
        self.base = (self.base + self.ini as u64).saturating_sub(datos.len() as u64);
        self.ini = 0;
        self.fin = total;
    }
}

/// Adaptador para leer en streaming desde un [`Lector`] como [`Origen`] de filtros.
pub struct ComoOrigen<'a, O: Origen>(pub &'a mut Lector<O>);

impl<O: Origen> Origen for ComoOrigen<'_, O> {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, filtros::ErrorFiltro> {
        self.0.leer_exacto(buf).map_err(|e| filtros::ErrorFiltro(e.to_string()))
    }
}
