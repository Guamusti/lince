//! Filtros de stream de PDF (ISO 32000-1, 7.4).
//!
//! Todo funciona en streaming: un filtro es un [`Origen`] que lee de otro [`Origen`]. Nunca se
//! materializa el stream entero, porque hay contenidos de cientos de MB y la descompresión puede
//! ser una bomba. Este crate no sabe nada de objetos PDF: quien lo usa traduce `/DecodeParms` a
//! los parámetros de cada filtro.
//!
//! Están todos los de ISO 32000-1.

mod ccitt;
mod dct;
mod flate;
mod inflador;
mod jbig2;
mod jpx;
mod mq;
mod paralelo;
mod predictor;
mod simples;

pub use ccitt::{Fax, ParametrosFax};
pub use dct::{Dct, cabecera_jpeg};
pub use flate::{Flate, inflar, inflar_con_sobrante};
pub use jbig2::Jbig2;
pub use jpx::{Jpx, ParametrosJpx, cabecera_jpx};
pub use paralelo::{FlateParalelo, LeerEn, MINIMO as MINIMO_PARALELO, Repartir};
pub use predictor::{Parametros, Predictor};
pub use simples::{A85, Bytes, Golpe, Hex, Lzw, PorGolpes, Tiradas};

/// Lo que dice la cabecera de una imagen JPEG o JPEG 2000.
#[derive(Clone, Copy, Debug)]
pub struct Cabecera {
    pub ancho: usize,
    pub alto: usize,
    /// Canales de color, y cuántos hay contando los demás.
    pub canales: usize,
    pub todos: usize,
    /// JPEG 2000: se pueden pedir menos canales y menos resolución.
    pub jpx: bool,
    /// Veces que se puede dejar en la mitad sin decodificarla entera.
    pub niveles: u32,
}

/// Error de un filtro: un mensaje corto para el usuario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorFiltro(pub String);

impl std::fmt::Display for ErrorFiltro {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ErrorFiltro {}

/// Una secuencia de bytes que se lee de principio a fin, por trozos.
pub trait Origen {
    /// Llena `buf` con los bytes siguientes y dice cuántos ha puesto. `Ok(0)` significa fin.
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro>;

    /// Pone los bytes siguientes en `buf` a partir de `n`, alargándolo si hace falta, y dice cuántos: al menos
    /// uno si quedan, unos `quiere` si se puede, y más si salen de una vez.
    fn anexar(&mut self, buf: &mut Vec<u8>, n: usize, quiere: usize) -> Result<usize, ErrorFiltro> {
        alargar(buf, n, n + quiere);
        let mut k = 0;
        while k < quiere {
            match self.leer(&mut buf[n + k..n + quiere]) {
                Ok(0) => break,
                Ok(l) => k += l,
                // Lo leído vale; el error saldrá otra vez en la siguiente.
                Err(_) if k > 0 => break,
                Err(e) => return Err(e),
            }
        }
        Ok(k)
    }

    /// Si se reparte entre los hilos la siguiente lectura: entonces no compensa hacer otra cosa a la vez.
    fn reparte(&self) -> bool {
        false
    }

    /// El inflador en paralelo, si lo que sigue sale directamente de uno.
    fn en_paralelo(&mut self) -> Option<&mut FlateParalelo> {
        None
    }
}

impl<O: Origen + ?Sized> Origen for Box<O> {
    fn reparte(&self) -> bool {
        (**self).reparte()
    }
    fn en_paralelo(&mut self) -> Option<&mut FlateParalelo> {
        (**self).en_paralelo()
    }
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        (**self).leer(buf)
    }
    fn anexar(&mut self, buf: &mut Vec<u8>, n: usize, quiere: usize) -> Result<usize, ErrorFiltro> {
        (**self).anexar(buf, n, quiere)
    }
}

impl<O: Origen + ?Sized> Origen for &mut O {
    fn reparte(&self) -> bool {
        (**self).reparte()
    }
    fn en_paralelo(&mut self) -> Option<&mut FlateParalelo> {
        (**self).en_paralelo()
    }
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        (**self).leer(buf)
    }
    fn anexar(&mut self, buf: &mut Vec<u8>, n: usize, quiere: usize) -> Result<usize, ErrorFiltro> {
        (**self).anexar(buf, n, quiere)
    }
}

/// Alarga un búfer hasta `largo` bytes por lo menos. Solo conserva los `n` primeros.
fn alargar(buf: &mut Vec<u8>, n: usize, largo: usize) {
    if buf.capacity() < largo {
        // La memoria recién pedida ya viene a cero, y así no se copia lo que no vale.
        let mut nuevo = vec![0; largo + largo / 4];
        nuevo[..n].copy_from_slice(&buf[..n]);
        *buf = nuevo;
    } else if buf.len() < largo {
        buf.resize(largo, 0);
    }
}

/// Un [`Origen`] sobre bytes en memoria.
pub struct EnMemoria<'a> {
    datos: &'a [u8],
}

impl<'a> EnMemoria<'a> {
    pub fn new(datos: &'a [u8]) -> Self {
        Self { datos }
    }
}

impl Origen for EnMemoria<'_> {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        let n = buf.len().min(self.datos.len());
        buf[..n].copy_from_slice(&self.datos[..n]);
        self.datos = &self.datos[n..];
        Ok(n)
    }
}

/// Un [`Origen`] dueño de sus bytes.
pub struct Propio {
    datos: Vec<u8>,
    pos: usize,
}

impl Propio {
    pub fn new(datos: Vec<u8>) -> Self {
        Self { datos, pos: 0 }
    }
}

impl Origen for Propio {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        let resto = &self.datos[self.pos..];
        let n = buf.len().min(resto.len());
        buf[..n].copy_from_slice(&resto[..n]);
        self.pos += n;
        Ok(n)
    }
}

/// Lee un origen entero a memoria, con un tope de bytes.
pub fn leer_todo(o: &mut dyn Origen, tope: usize) -> Result<Vec<u8>, ErrorFiltro> {
    let mut sal = Vec::new();
    let mut n = 0;
    if let Some(f) = o.en_paralelo() {
        f.se_lee_entero();
    }
    loop {
        // Cada vez más: lo que se lee entero suele ser corto.
        let quiere = n.clamp(4 << 10, 4 << 20).min((tope - n).saturating_add(1));
        let k = o.anexar(&mut sal, n, quiere)?;
        if k == 0 {
            break;
        }
        n += k;
        if n > tope {
            return Err(ErrorFiltro(format!("el stream pasa del tope de {tope} bytes")));
        }
    }
    sal.truncate(n);
    if sal.capacity() / 2 > n {
        sal.shrink_to_fit();
    }
    Ok(sal)
}
