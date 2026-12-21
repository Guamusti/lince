//! [`lince::Fuente`] sobre un fichero, con lecturas posicionales (`pread` / `ReadFile` con
//! desplazamiento): sin cargarlo entero.
//!
//! En Windows las lecturas sobre un mismo handle síncrono van en fila aunque lleven
//! desplazamiento, así que se guarda un pequeño juego de handles: cada lectura toma uno libre
//! (o abre otro, hasta un tope) y lo devuelve al terminar.

use std::fs::File;
use std::sync::Mutex;

use lince::{Error, Fuente, Resultado};

/// Handles abiertos como mucho.
const TOPE_HANDLES: usize = 64;

pub struct FuenteFichero {
    ruta: String,
    libres: Mutex<Vec<File>>,
    abiertos: Mutex<usize>,
    largo: u64,
}

impl FuenteFichero {
    pub fn abrir(ruta: &str) -> Resultado<Self> {
        let f = File::open(ruta).map_err(|e| Error::new(format!("no se puede abrir {ruta}: {e}")))?;
        let largo = f.metadata().map_err(|e| Error::new(format!("no se puede leer {ruta}: {e}")))?.len();
        Ok(Self { ruta: ruta.to_string(), libres: Mutex::new(vec![f]), abiertos: Mutex::new(1), largo })
    }

    fn tomar(&self) -> Resultado<File> {
        let envenenado = || Error::new("fuente envenenada");
        if let Some(f) = self.libres.lock().map_err(|_| envenenado())?.pop() {
            return Ok(f);
        }
        let mut n = self.abiertos.lock().map_err(|_| envenenado())?;
        if *n < TOPE_HANDLES
            && let Ok(f) = File::open(&self.ruta)
        {
            *n += 1;
            return Ok(f);
        }
        drop(n);
        // Tope alcanzado: se espera a que alguno quede libre.
        loop {
            if let Some(f) = self.libres.lock().map_err(|_| envenenado())?.pop() {
                return Ok(f);
            }
            std::thread::yield_now();
        }
    }
}

impl Fuente for FuenteFichero {
    fn longitud(&self) -> u64 {
        self.largo
    }

    fn leer_en(&self, off: u64, buf: &mut [u8]) -> Resultado<usize> {
        if off >= self.largo || buf.is_empty() {
            return Ok(0);
        }
        let f = self.tomar()?;
        #[cfg(unix)]
        let r = std::os::unix::fs::FileExt::read_at(&f, buf, off);
        #[cfg(windows)]
        let r = std::os::windows::fs::FileExt::seek_read(&f, buf, off);
        if let Ok(mut l) = self.libres.lock() {
            l.push(f);
        }
        r.map_err(|e| Error::new(format!("error de lectura: {e}")))
    }
}
