//! Lince en WebAssembly, sin wasm-bindgen: enteros, punteros y la memoria lineal.
//!
//! JavaScript pone una función, `lince.leer(doc, desde, puntero, largo) -> leídos`, que copia bytes del
//! PDF (en un worker, con `FileReaderSync` sobre el `Blob`); así nunca se carga el fichero entero. Un
//! documento se abre con un número que elige JavaScript y que se le devuelve en cada lectura.
//!
//! Los resultados quedan en un búfer propio hasta la siguiente llamada: `salida()` y `salida_largo()`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use lince::{Documento, Error, Fuente, Opciones, Ref, Resultado, Secuencial};

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "lince")]
unsafe extern "C" {
    fn leer(doc: u32, desde: f64, p: *mut u8, largo: usize) -> usize;
}

/// Fuera del navegador no hay quien lea: solo sirve para que el proyecto entero compile.
#[cfg(not(target_arch = "wasm32"))]
unsafe fn leer(_doc: u32, _desde: f64, _donde: *mut u8, _largo: usize) -> usize {
    0
}

struct Remota {
    doc: u32,
    largo: u64,
}

impl Fuente for Remota {
    fn longitud(&self) -> u64 {
        self.largo
    }
    fn leer_en(&self, desde: u64, buf: &mut [u8]) -> Resultado<usize> {
        let n = (buf.len() as u64).min(self.largo.saturating_sub(desde)) as usize;
        if n == 0 {
            return Ok(0);
        }
        // SAFETY: `leer` escribe como mucho `n` bytes en `buf`, que los tiene.
        let k = unsafe { leer(self.doc, desde as f64, buf.as_mut_ptr(), n) };
        if k > n { Err(Error::new("lectura imposible")) } else { Ok(k) }
    }
}

thread_local! {
    static DOCS: RefCell<HashMap<u32, Documento>> = RefCell::default();
    static ENTRADA: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static SALIDA: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static AVISOS: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Prepara un búfer de entrada (contraseña, capas) y da dónde escribirlo.
#[unsafe(no_mangle)]
pub extern "C" fn entrada(largo: usize) -> *mut u8 {
    ENTRADA.with_borrow_mut(|v| {
        v.clear();
        v.resize(largo, 0);
        v.as_mut_ptr()
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn salida() -> *const u8 {
    SALIDA.with_borrow(|v| v.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn salida_largo() -> usize {
    SALIDA.with_borrow(Vec::len)
}

/// Avisos del último dibujo, o el error de la última llamada, en UTF-8.
#[unsafe(no_mangle)]
pub extern "C" fn avisos() -> *const u8 {
    AVISOS.with_borrow(|v| v.as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn avisos_largo() -> usize {
    AVISOS.with_borrow(String::len)
}

fn acabar(r: Resultado<(Vec<u8>, String)>) -> bool {
    let (bien, v, a) = match r {
        Ok((v, a)) => (true, v, a),
        Err(e) => (false, Vec::new(), e.to_string()),
    };
    SALIDA.set(v);
    AVISOS.set(a);
    bien
}

/// Abre un PDF de `largo` bytes; la contraseña, si la hay, está en la entrada. Devuelve sus páginas, o 0
/// si no se puede.
#[unsafe(no_mangle)]
pub extern "C" fn abrir(doc: u32, largo: f64) -> usize {
    // Un pánico para la instancia, pero su mensaje se puede leer después.
    std::panic::set_hook(Box::new(|p| AVISOS.set(p.to_string())));
    let clave = ENTRADA.take();
    let fuente = Arc::new(Remota { doc, largo: largo as u64 });
    let r = if clave.is_empty() {
        Documento::abrir_con(fuente, Arc::new(Secuencial))
    } else {
        Documento::abrir_con_clave(fuente, &clave)
    };
    let mut n = 0;
    acabar(r.and_then(|d| {
        n = d.paginas()?;
        DOCS.with_borrow_mut(|v| v.insert(doc, d));
        Ok((Vec::new(), String::new()))
    }));
    n
}

#[unsafe(no_mangle)]
pub extern "C" fn cerrar(doc: u32) {
    DOCS.with_borrow_mut(|v| v.remove(&doc));
}

/// Dibuja una ventana de una página (desde 1) con la matriz dada, de unidades de usuario a píxeles, y
/// deja el RGBA en la salida. `modo`: bit 0, sin campos de formulario; bit 1, las capas apagadas son las de
/// la entrada (pares de `u32`: objeto y generación).
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub extern "C" fn dibujar(
    doc: u32,
    pagina: usize,
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
    ancho: u32,
    alto: u32,
    modo: u32,
) -> bool {
    let entrada = ENTRADA.take();
    let u = |b: &[u8; 4]| u32::from_le_bytes(*b);
    let apagadas = entrada.as_chunks::<4>().0.as_chunks::<2>().0.iter().map(|[n, g]| Ref { num: u(n), generacion: u(g) as u16 });
    let o = Opciones { sin_campos: modo & 1 != 0, apagadas: (modo & 2 != 0).then(|| apagadas.collect()), ..Opciones::default() };
    acabar(DOCS.with_borrow(|v| {
        let d2 = v.get(&doc).ok_or_else(|| Error::new("documento sin abrir"))?;
        let previo = SALIDA.take();
        if !previo.is_empty() {
            d2.reciclar(previo);
        }
        let (px, av) = d2.dibujar_ventana(pagina, [a, b, c, d, e, f], ancho, alto, &o)?;
        Ok((px, av.into_iter().collect::<Vec<_>>().join("\n")))
    }))
}
