//! [`motor::Fuente`] sobre un fichero, con lecturas posicionales (`pread` / `ReadFile` con
//! desplazamiento): sin cargarlo entero y sin estado compartido de posición.

use std::fs::File;

use motor::{Error, Fuente, Resultado};

pub struct FuenteFichero {
    f: File,
    largo: u64,
}

impl FuenteFichero {
    pub fn abrir(ruta: &str) -> Resultado<Self> {
        let f = File::open(ruta).map_err(|e| Error::new(format!("no se puede abrir {ruta}: {e}")))?;
        let largo = f.metadata().map_err(|e| Error::new(format!("no se puede leer {ruta}: {e}")))?.len();
        Ok(Self { f, largo })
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
        #[cfg(unix)]
        let r = std::os::unix::fs::FileExt::read_at(&self.f, buf, off);
        #[cfg(windows)]
        let r = std::os::windows::fs::FileExt::seek_read(&self.f, buf, off);
        r.map_err(|e| Error::new(format!("error de lectura: {e}")))
    }
}
