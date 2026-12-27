//! Interpreta el contenido de una página a trozos y en paralelo, con el mismo resultado que en secuencia.
//!
//! El texto se corta detrás de operadores en los que el lector no puede estar a medias de nada. Cada corte es una
//! suposición, y se demuestra: cada trozo se recorre entero desde su corte y tiene que acabar justo en el corte
//! siguiente, sin nada abierto. Como el primero empieza sobre seguro, todos los que casan uno detrás de otro son
//! buenos. En ese recorrido se saca además un *resumen*: el texto de los operadores que dejan huella en
//! el estado gráfico, sin lo que va entre `q` y `Q` ni lo que luego se vuelve a poner. Ejecutar los resúmenes en
//! orden, con el intérprete de siempre, da el estado con el que empieza cada trozo, y con él los trozos se
//! interpretan a la vez, cada uno en su lista de dibujo.
//!
//! Lo que no se sabe tratar así (formularios, imágenes, patrones, capas opcionales, sintaxis rara…) corta la
//! cadena: desde ahí se sigue en secuencia.

use std::sync::{Arc, Condvar, Mutex};

use filtros::{EnMemoria, ErrorFiltro, FlateParalelo, Origen};
use raster::{Indice, Lista, Matriz, Obra, Op, Punto, Regla, Reparto, Taller, Tinta, Trayecto, trazar};
use sintaxis::{Documento, Lector, Objeto, Resultado};

use crate::contenido::{Avisos, CLASE, Cabecera, Interprete, Pausa, SUBS_TRAZO, es_regular, numero};
use crate::estado::Estado;
use crate::fuente::CacheFuentes;
use crate::grabar::{Destino, TOPE_LISTA};
use crate::texto::Fuentes;

/// Contenido a partir del que merece la pena.
const MINIMO: usize = 32 << 10;
/// Lo que se junta antes de repartir.
const LOTE: usize = 16 << 20;
/// Tamaño de los trozos: el contenido entre 64, entre estos límites. No depende de los hilos.
const TROZO: (usize, usize) = (6 << 10, 256 << 10);
/// Trozos que se interpretan antes de poner sus listas en la página.
const TANDA: usize = 64;
/// Veces que se vuelve a probar con trozos después de algo que no se puede trocear.
const VUELTAS: usize = 8;
/// Dónde se busca un corte, desde donde tocaría.
const BUSCA: usize = 64 << 10;
/// Con más `q` abiertos no se reparte: cada trozo se lleva una copia.
const TOPE_PILA: usize = 64;
/// Bytes de recortes en un nivel del resumen a partir de los que se olvidan. El trozo siguiente no sabe entonces
/// qué se ve, solo que no es más de lo que se veía.
const TOPE_RECORTES: usize = 4 << 10;

/// Un sitio donde cortar.
#[derive(Clone, Copy)]
struct Corte {
    pos: usize,
    /// Si hay un path a medias.
    abierto: bool,
    /// Si además lo que viene sigue el último subpath: su punto actual.
    actual: Option<(f64, f64)>,
}

/// Sitio delante de cada pieza de [`Interprete::ejecutar_tuberia`] para lo que queda de la anterior.
const CABEZA_MAXIMA: usize = 256 << 10;
/// Lo que se le puede acumular a una banda antes de pintarla, en bytes de todas las listas que le faltan.
const ATRASO: usize = 8 << 20;

/// Lo que sobra de una pieza, desde el último corte, y ese corte.
type Cola = Arc<(Vec<u8>, Corte)>;

/// Lo que unas piezas dejan a otras en [`Interprete::ejecutar_tuberia`], por su orden.
struct Relevo {
    /// Con lo que empieza cada pieza: el final de la anterior, y el corte.
    colas: Vec<Option<Cola>>,
    arranques: Vec<Option<Arranque>>,
    hechos: Vec<Option<(Hecho, (usize, usize))>>,
    /// La primera pieza que no se ha podido hacer.
    roto: usize,
    /// Las que ya han dado su lista para pintar, y si hay modos de fusión en ellas.
    puestas: usize,
    funde: bool,
}

impl Relevo {
    /// Pasa a la obra, en orden, las listas de las piezas que ya están. `false` si hay que parar: a la siguiente le
    /// falta acabar un path de las anteriores, que se pinta entre todos los hilos.
    fn entregar(&mut self, obra: &Obra) -> bool {
        while self.puestas < self.roto
            && let Some(Some((h, _))) = self.hechos.get_mut(self.puestas)
        {
            if matches!(h.cabecera, Cabecera::Hecha(..)) {
                return false;
            }
            let (l, i) = (std::mem::take(&mut h.lista), std::mem::take(&mut h.indice));
            if !l.is_empty() {
                self.funde |= l.funde;
                obra.poner(Arc::new((l, i)));
            }
            self.puestas += 1;
        }
        true
    }
}

fn poner<T>(v: &mut Vec<Option<T>>, k: usize, x: T) {
    if v.len() <= k {
        v.resize_with(k + 1, || None);
    }
    v[k] = Some(x);
}

/// Espera a que `f` dé algo. `None` si ha fallado una pieza de la que depende la `k`.
fn esperar<T>(paso: &Mutex<Relevo>, hay: &Condvar, k: usize, f: impl Fn(&mut Relevo) -> Option<T>) -> Option<T> {
    let mut p = paso.lock().ok()?;
    loop {
        if p.roto <= k {
            return None;
        }
        if let Some(x) = f(&mut p) {
            return Some(x);
        }
        p = hay.wait(p).ok()?;
    }
}

/// Si un hilo entra en pánico, que los demás no lo esperen.
struct Aviso<'a>(&'a Mutex<Relevo>, &'a Condvar);

impl Drop for Aviso<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).roto = 0;
            self.1.notify_all();
        }
    }
}

/// Un sitio donde cortar cerca del final: mejor si es entre dos paths.
fn cortar_final(v: &[u8]) -> Option<Corte> {
    let mut desde = v.len().saturating_sub(1 << 10);
    let mut peor = None;
    while let Some(c) = buscar(v, desde) {
        if !c.abierto {
            return Some(c);
        }
        desde = c.pos;
        peor = Some(c);
    }
    peor.or_else(|| [8 << 10, BUSCA].iter().find_map(|n| buscar(v, v.len().saturating_sub(*n))))
}

/// Uno por parámetro. Los colores tienen dos: el espacio (o el color de una vez) y el color en ese espacio.
const FIJOS: usize = 16;

/// Lo que se ha puesto en un nivel de `q`, por trozos del texto.
#[derive(Default)]
struct Nivel {
    /// En orden: lo que se acumula (`cm`, `gs`, recortes) y si es un recorte.
    v: Vec<(usize, usize, bool)>,
    recortes: usize,
    /// Se han olvidado recortes.
    vago: bool,
    /// Lo último que se ha puesto de cada parámetro.
    fijos: [(usize, usize); FIJOS],
}

impl Nivel {
    fn limpiar(&mut self) {
        self.v.clear();
        (self.recortes, self.vago, self.fijos) = (0, false, [(0, 0); FIJOS]);
    }

    /// Deja lo puesto hasta ahora antes de lo que venga.
    fn asentar(&mut self) {
        for f in &mut self.fijos {
            if f.0 < f.1 {
                self.v.push((f.0, f.1, false));
            }
            *f = (0, 0);
        }
    }

    fn recortar(&mut self, r: (usize, usize)) {
        self.recortes += r.1 - r.0;
        self.v.push((r.0, r.1, true));
        if self.recortes > TOPE_RECORTES {
            self.v.retain(|x| !x.2);
            (self.recortes, self.vago) = (0, true);
        }
    }
}

/// Lo que deja un trozo en el estado.
struct Resumen {
    /// `Q` que cierran niveles de antes del trozo.
    cierra: usize,
    /// Por niveles de `q` que quedan abiertos: el texto, y si falta algún recorte.
    niveles: Vec<(Vec<u8>, bool)>,
    /// `EMC` que cierran marcas de antes del trozo, y marcas que deja abiertas. Ninguna oculta nada.
    marcas: (usize, usize),
}

impl Resumen {
    #[inline]
    fn es_vacio(&self) -> bool {
        self.cierra == 0 && self.niveles.len() == 1 && self.niveles[0].0.is_empty() && !self.niveles[0].1
    }
}

/// Texto ya leído y lo que falta por leer.
struct Previo<'a, O> {
    datos: &'a [u8],
    resto: O,
}

impl<O: Origen> Origen for Previo<'_, O> {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        if self.datos.is_empty() {
            return self.resto.leer(buf);
        }
        let n = self.datos.len().min(buf.len());
        buf[..n].copy_from_slice(&self.datos[..n]);
        self.datos = &self.datos[n..];
        Ok(n)
    }
}

#[inline]
fn blanco(c: u8) -> bool {
    CLASE[c as usize] == 1
}

/// El operador que viene detrás de los números que hay a partir de `i`; vacío si no se ve entero.
fn proximo(v: &[u8], mut i: usize) -> &[u8] {
    let tope = v.len().min(i + 400);
    while i < tope && (blanco(v[i]) || matches!(v[i], b'0'..=b'9' | b'+' | b'-' | b'.')) {
        i += 1;
    }
    let n = v[i..tope].iter().take_while(|c| es_regular(**c)).count();
    if i + n == tope { &[] } else { &v[i..i + n] }
}

/// Los dos números que hay justo antes de `i`.
fn anteriores(v: &[u8], mut i: usize) -> Option<(f64, f64)> {
    let mut r = [0.0; 2];
    for x in r.iter_mut().rev() {
        while i > 0 && blanco(v[i - 1]) {
            i -= 1;
        }
        let f = i;
        while i > 0 && f - i < 24 && es_regular(v[i - 1]) {
            i -= 1;
        }
        let mut b = [b' '; 26];
        b[..f - i].copy_from_slice(&v[i..f]);
        *x = numero(&b).filter(|n| n.1 == f - i)?.0;
    }
    Some((r[0], r[1]))
}

/// El primer sitio a partir de `desde` donde se puede cortar.
fn buscar(v: &[u8], desde: usize) -> Option<Corte> {
    let mut i = desde.max(1);
    let tope = v.len().min(desde + BUSCA);
    while i < tope {
        if !blanco(v[i - 1]) || !v[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let n = v[i..tope].iter().take_while(|c| es_regular(**c)).count();
        let fin = i + n;
        if fin >= tope {
            return None;
        }
        // Lo que sigue puede ir pegado, si empieza por un delimitador: `f/DeviceRGB cs`.
        if blanco(v[fin]) || matches!(v[fin], b'/' | b'[' | b'(' | b'<') {
            let pos = fin + blanco(v[fin]) as usize;
            match &v[i..fin] {
                b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" | b"ET" | b"Q" => {
                    return Some(Corte { pos, abierto: false, actual: None });
                }
                op @ (b"l" | b"re" | b"h") => match proximo(v, pos) {
                    b"m" | b"re" => return Some(Corte { pos, abierto: true, actual: None }),
                    b"l" | b"c" | b"v" | b"y" if op == b"l" => {
                        if let Some(p) = anteriores(v, i) {
                            return Some(Corte { pos, abierto: true, actual: Some(p) });
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        i = fin;
    }
    None
}

/// Recorre `v` desde un corte hasta `fin`. `None` si no acaba justo ahí, entre dos operadores, o si hay algo que
/// no se sabe tratar por trozos.
fn recorrer(v: &[u8], ini: &Corte, fin: usize) -> Option<Resumen> {
    let v = &v[..fin];
    let mut i = ini.pos;
    let mut niveles: Vec<Nivel> = vec![Nivel::default()];
    let mut prof = 0;
    let mut cierra = 0usize;
    // Operandos: dónde empiezan, si hay, cuántos números y dónde empieza el último.
    let (mut op_ini, mut hay, mut nums, mut ultimo) = (0, false, 0usize, 0);
    // Listas y diccionarios abiertos: el carácter que cierra cada uno (pila fija en pila, sin heap).
    let mut corchetes = [0u8; 64];
    let mut n_corch = 0usize;
    let mut marcas = (0, 0);
    // El path a medias: si lo hay, si empezó antes del trozo y dónde.
    let (mut abierto, mut antes, mut path_ini) = (ini.abierto, ini.abierto, 0);
    let mut recorta = false;
    let mut texto = false;
    while i < fin {
        while i < fin && blanco(v[i]) {
            i += 1;
        }
        if i >= fin {
            break;
        }
        let c = v[i];
        if !hay && c != b'%' {
            (op_ini, hay) = (i, true);
        }
        match c {
            b'0'..=b'9' | b'-' | b'+' | b'.' => {
                if n_corch == 0 {
                    loop {
                        ultimo = i;
                        let c0 = v[i];
                        if c0 == b'-' || c0 == b'+' {
                            i += 1;
                        }
                        let d0 = i;
                        while i < fin && v[i].wrapping_sub(b'0') < 10 {
                            i += 1;
                        }
                        let mut cifras = i - d0;
                        if i < fin && v[i] == b'.' {
                            i += 1;
                            let f0 = i;
                            while i < fin && v[i].wrapping_sub(b'0') < 10 {
                                i += 1;
                            }
                            cifras += i - f0;
                        }
                        if cifras == 0 || cifras > 30 || (i < fin && es_regular(v[i])) {
                            return None;
                        }
                        nums += 1;
                        while i < fin && matches!(v[i], b' ' | b'\n' | b'\r' | b'\t') {
                            i += 1;
                        }
                        if i >= fin {
                            break;
                        }
                        let sig = v[i];
                        if matches!(sig, b'0'..=b'9' | b'-' | b'+' | b'.') {
                            continue;
                        }
                        // Atajo directo del operador tras los números sin volver al `match` exterior.
                        if i + 1 == fin || !es_regular(v[i + 1]) {
                            let ok = match sig {
                                b'm' | b'l' => {
                                    if nums < 2 {
                                        return None;
                                    }
                                    if !abierto {
                                        (abierto, path_ini) = (true, op_ini);
                                    }
                                    true
                                }
                                b'v' | b'y' => {
                                    if nums < 4 {
                                        return None;
                                    }
                                    if !abierto {
                                        (abierto, path_ini) = (true, op_ini);
                                    }
                                    true
                                }
                                b'c' => {
                                    if nums < 6 {
                                        return None;
                                    }
                                    if !abierto {
                                        (abierto, path_ini) = (true, op_ini);
                                    }
                                    true
                                }
                                b'g' if !abierto && !recorta => {
                                    let n = &mut niveles[prof];
                                    n.fijos[12] = (op_ini, i + 1);
                                    n.fijos[13] = (0, 0);
                                    true
                                }
                                b'G' if !abierto && !recorta => {
                                    let n = &mut niveles[prof];
                                    n.fijos[14] = (op_ini, i + 1);
                                    n.fijos[15] = (0, 0);
                                    true
                                }
                                b'w' if !abierto && !recorta => {
                                    niveles[prof].fijos[7] = (op_ini, i + 1);
                                    true
                                }
                                _ => false,
                            };
                            if ok {
                                i += 1;
                                while i < fin && matches!(v[i], b' ' | b'\n' | b'\r' | b'\t') {
                                    i += 1;
                                }
                                (hay, nums) = (false, 0);
                                // Atajo de cierre/pintado inmediato tras `c`/`l`/`v`/`y` (`c h`, `c f`, `l h f`, ...).
                                while i < fin && (i + 1 == fin || !es_regular(v[i + 1])) {
                                    match v[i] {
                                        b'h' => {
                                            if !abierto {
                                                (abierto, path_ini) = (true, i);
                                            }
                                        }
                                        b'S' | b's' | b'f' | b'F' | b'B' | b'b' | b'n' => {
                                            if recorta {
                                                niveles[prof].recortar((path_ini, i));
                                            }
                                            (abierto, antes, recorta) = (false, false, false);
                                        }
                                        _ => break,
                                    }
                                    i += 1;
                                    while i < fin && matches!(v[i], b' ' | b'\n' | b'\r' | b'\t') {
                                        i += 1;
                                    }
                                }
                                if i < fin && matches!(v[i], b'0'..=b'9' | b'-' | b'+' | b'.') {
                                    (op_ini, hay) = (i, true);
                                    continue;
                                }
                            }
                        } else if i + 1 < fin && (i + 2 == fin || !es_regular(v[i + 2])) {
                            let ok = match [sig, v[i + 1]] {
                                [b'r', b'e'] => {
                                    if nums < 4 {
                                        return None;
                                    }
                                    if !abierto {
                                        (abierto, path_ini) = (true, op_ini);
                                    }
                                    true
                                }
                                [b'T', b'f'] if !abierto && !recorta => {
                                    niveles[prof].fijos[5] = (op_ini, i + 2);
                                    true
                                }
                                [b'T', b'm'] | [b'T', b'd'] if !abierto && !recorta && texto => true,
                                [b'r', b'g'] if !abierto && !recorta => {
                                    let n = &mut niveles[prof];
                                    n.fijos[12] = (op_ini, i + 2);
                                    n.fijos[13] = (0, 0);
                                    true
                                }
                                [b'R', b'G'] if !abierto && !recorta => {
                                    let n = &mut niveles[prof];
                                    n.fijos[14] = (op_ini, i + 2);
                                    n.fijos[15] = (0, 0);
                                    true
                                }
                                [b's', b'c'] if !abierto && !recorta && !v[op_ini..i].contains(&b'/') => {
                                    niveles[prof].fijos[13] = (op_ini, i + 2);
                                    true
                                }
                                [b'S', b'C'] if !abierto && !recorta && !v[op_ini..i].contains(&b'/') => {
                                    niveles[prof].fijos[15] = (op_ini, i + 2);
                                    true
                                }
                                [b'c', b'm'] if !abierto && !recorta && !texto => {
                                    if nums < 6 {
                                        return None;
                                    }
                                    niveles[prof].v.push((op_ini, i + 2, false));
                                    true
                                }
                                _ => false,
                            };
                            if ok {
                                i += 2;
                                while i < fin && matches!(v[i], b' ' | b'\n' | b'\r' | b'\t') {
                                    i += 1;
                                }
                                (hay, nums) = (false, 0);
                                if i < fin && matches!(v[i], b'0'..=b'9' | b'-' | b'+' | b'.') {
                                    (op_ini, hay) = (i, true);
                                    continue;
                                }
                            }
                        } else if i + 2 < fin
                            && (i + 3 == fin || !es_regular(v[i + 3]))
                            && !abierto
                            && !recorta
                            && !v[op_ini..i].contains(&b'/')
                        {
                            let ok = match [sig, v[i + 1], v[i + 2]] {
                                [b's', b'c', b'n'] => {
                                    niveles[prof].fijos[13] = (op_ini, i + 3);
                                    true
                                }
                                [b'S', b'C', b'N'] => {
                                    niveles[prof].fijos[15] = (op_ini, i + 3);
                                    true
                                }
                                _ => false,
                            };
                            if ok {
                                i += 3;
                                while i < fin && matches!(v[i], b' ' | b'\n' | b'\r' | b'\t') {
                                    i += 1;
                                }
                                (hay, nums) = (false, 0);
                                if i < fin && matches!(v[i], b'0'..=b'9' | b'-' | b'+' | b'.') {
                                    (op_ini, hay) = (i, true);
                                    continue;
                                }
                            }
                        }
                        break;
                    }
                } else {
                    ultimo = i;
                    if c == b'-' || c == b'+' {
                        i += 1;
                    }
                    let d0 = i;
                    while i < fin && v[i].wrapping_sub(b'0') < 10 {
                        i += 1;
                    }
                    let mut cifras = i - d0;
                    if i < fin && v[i] == b'.' {
                        i += 1;
                        let f0 = i;
                        while i < fin && v[i].wrapping_sub(b'0') < 10 {
                            i += 1;
                        }
                        cifras += i - f0;
                    }
                    if cifras == 0 || cifras > 30 || (i < fin && es_regular(v[i])) {
                        return None;
                    }
                }
            }
            b'/' => {
                i += 1;
                while i < fin && es_regular(v[i]) {
                    i += 1;
                }
            }
            b'(' => {
                i += 1;
                let mut n = 1usize;
                while i < fin {
                    match v[i] {
                        b')' => {
                            i += 1;
                            n -= 1;
                            if n == 0 {
                                break;
                            }
                        }
                        b'(' => {
                            i += 1;
                            n += 1;
                        }
                        b'\\' => {
                            i += 2;
                        }
                        _ => i += 1,
                    }
                }
                if n != 0 || i > fin {
                    return None;
                }
            }
            b'<' if v.get(i + 1) == Some(&b'<') => {
                if n_corch >= corchetes.len() {
                    return None;
                }
                corchetes[n_corch] = b'>';
                n_corch += 1;
                i += 2;
            }
            b'>' if v.get(i + 1) == Some(&b'>') && n_corch > 0 && corchetes[n_corch - 1] == b'>' => {
                n_corch -= 1;
                i += 2;
            }
            b'<' => {
                i += 1;
                while i < fin && (v[i].is_ascii_hexdigit() || blanco(v[i])) {
                    i += 1;
                }
                if *v.get(i)? != b'>' {
                    return None;
                }
                i += 1;
            }
            b'[' => {
                if n_corch >= corchetes.len() {
                    return None;
                }
                corchetes[n_corch] = b']';
                n_corch += 1;
                i += 1;
            }
            b']' if n_corch > 0 && corchetes[n_corch - 1] == b']' => {
                n_corch -= 1;
                i += 1;
            }
            b'%' => {
                while i < fin && v[i] != b'\n' && v[i] != b'\r' {
                    i += 1;
                }
                // El corte puede haber caído dentro del comentario.
                if i == fin {
                    return None;
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'\'' if n_corch == 0 => {
                // Atajo 1–2 bytes para los operadores más frecuentes antes del `match` completo.
                if i + 1 == fin || !es_regular(v[i + 1]) {
                    let atendido = match c {
                        b'm' | b'l' => {
                            if nums < 2 {
                                return None;
                            }
                            if !abierto {
                                (abierto, path_ini) = (true, op_ini);
                            }
                            true
                        }
                        b'v' | b'y' => {
                            if nums < 4 {
                                return None;
                            }
                            if !abierto {
                                (abierto, path_ini) = (true, op_ini);
                            }
                            true
                        }
                        b'c' => {
                            if nums < 6 {
                                return None;
                            }
                            if !abierto {
                                (abierto, path_ini) = (true, op_ini);
                            }
                            true
                        }
                        b'h' => {
                            if !abierto {
                                (abierto, path_ini) = (true, op_ini);
                            }
                            true
                        }
                        b'S' | b's' | b'f' | b'F' | b'B' | b'b' | b'n' => {
                            if recorta {
                                niveles[prof].recortar((path_ini, op_ini));
                            }
                            (abierto, antes, recorta) = (false, false, false);
                            true
                        }
                        b'W' => {
                            if !abierto || antes {
                                return None;
                            }
                            recorta = true;
                            true
                        }
                        b'q' if !abierto && !recorta && !texto => {
                            prof += 1;
                            match niveles.get_mut(prof) {
                                Some(n) => n.limpiar(),
                                None => niveles.push(Nivel::default()),
                            }
                            true
                        }
                        b'Q' if !abierto && !recorta && !texto => {
                            if prof > 0 {
                                prof -= 1;
                            } else {
                                cierra += 1;
                                niveles[0].limpiar();
                            }
                            true
                        }
                        b'g' | b'k' if !abierto && !recorta => {
                            let n = &mut niveles[prof];
                            n.fijos[12] = (op_ini, i + 1);
                            n.fijos[13] = (0, 0);
                            true
                        }
                        b'G' | b'K' if !abierto && !recorta => {
                            let n = &mut niveles[prof];
                            n.fijos[14] = (op_ini, i + 1);
                            n.fijos[15] = (0, 0);
                            true
                        }
                        b'w' | b'J' | b'j' | b'M' | b'd' if !abierto && !recorta => {
                            if nums == 0 {
                                return None;
                            }
                            let k = match c {
                                b'w' => 7,
                                b'J' => 8,
                                b'j' => 9,
                                b'M' => 10,
                                _ => 11,
                            };
                            niveles[prof].fijos[k] = (op_ini, i + 1);
                            true
                        }
                        _ => false,
                    };
                    if atendido {
                        i += 1;
                        if i < fin && (v[i] == b' ' || v[i] == b'\n') {
                            i += 1;
                        }
                        (hay, nums) = (false, 0);
                        continue;
                    }
                } else if i + 2 == fin || !es_regular(v[i + 2]) {
                    let atendido = match [c, v[i + 1]] {
                        [b'r', b'e'] => {
                            if nums < 4 {
                                return None;
                            }
                            if !abierto {
                                (abierto, path_ini) = (true, op_ini);
                            }
                            true
                        }
                        [b'f', b'*'] | [b'B', b'*'] | [b'b', b'*'] => {
                            if recorta {
                                niveles[prof].recortar((path_ini, op_ini));
                            }
                            (abierto, antes, recorta) = (false, false, false);
                            true
                        }
                        [b'W', b'*'] => {
                            if !abierto || antes {
                                return None;
                            }
                            recorta = true;
                            true
                        }
                        [b'r', b'g'] | [b'c', b's'] if !abierto && !recorta => {
                            let n = &mut niveles[prof];
                            n.fijos[12] = (op_ini, i + 2);
                            n.fijos[13] = (0, 0);
                            true
                        }
                        [b'R', b'G'] | [b'C', b'S'] if !abierto && !recorta => {
                            let n = &mut niveles[prof];
                            n.fijos[14] = (op_ini, i + 2);
                            n.fijos[15] = (0, 0);
                            true
                        }
                        [b'B', b'T'] if !abierto && !recorta => {
                            if std::mem::replace(&mut texto, true) {
                                return None;
                            }
                            true
                        }
                        [b'E', b'T'] if !abierto && !recorta => {
                            if !std::mem::replace(&mut texto, false) {
                                return None;
                            }
                            true
                        }
                        [b'T', b'j'] | [b'T', b'J'] | [b'T', b'm'] | [b'T', b'd'] | [b'T', b'*']
                            if !abierto && !recorta && texto =>
                        {
                            true
                        }
                        [b'T', b'f'] if !abierto && !recorta => {
                            if nums == 0 {
                                return None;
                            }
                            niveles[prof].fijos[5] = (op_ini, i + 2);
                            true
                        }
                        [b'T', b'D'] if !abierto && !recorta && texto => {
                            if nums < 2 {
                                return None;
                            }
                            niveles[prof].fijos[0] = (op_ini, i + 2);
                            true
                        }
                        [b'c', b'm'] if !abierto && !recorta && !texto => {
                            if nums < 6 {
                                return None;
                            }
                            niveles[prof].v.push((op_ini, i + 2, false));
                            true
                        }
                        [b'g', b's'] if !abierto && !recorta => {
                            let n = &mut niveles[prof];
                            n.asentar();
                            n.v.push((op_ini, i + 2, false));
                            true
                        }
                        _ => false,
                    };
                    if atendido {
                        i += 2;
                        if i < fin && (v[i] == b' ' || v[i] == b'\n') {
                            i += 1;
                        }
                        (hay, nums) = (false, 0);
                        continue;
                    }
                }
                let o = i;
                while i < fin && es_regular(v[i]) {
                    i += 1;
                }
                let op = &v[o..i];
                let nivel = &mut niveles[prof];
                let fijo = |n: &mut Nivel, k: usize| n.fijos[k] = (op_ini, i);
                let vale = match op {
                    b"m" | b"l" => nums >= 2,
                    b"re" | b"v" | b"y" => nums >= 4,
                    b"c" => nums >= 6,
                    b"h" => true,
                    b"W" | b"W*" => {
                        recorta = true;
                        // Un recorte con un path de antes del trozo no se puede resumir.
                        abierto && !antes
                    }
                    b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" | b"n" => {
                        if recorta {
                            nivel.recortar((path_ini, op_ini));
                        }
                        (abierto, antes, recorta) = (false, false, false);
                        true
                    }
                    // Lo demás no puede ir en mitad de un path.
                    _ if abierto || recorta => false,
                    b"q" if !texto => {
                        prof += 1;
                        match niveles.get_mut(prof) {
                            Some(n) => n.limpiar(),
                            None => niveles.push(Nivel::default()),
                        }
                        true
                    }
                    b"Q" if !texto => {
                        if prof > 0 {
                            prof -= 1;
                        } else {
                            cierra += 1;
                            nivel.limpiar();
                        }
                        true
                    }
                    b"cm" if !texto => {
                        nivel.v.push((op_ini, i, false));
                        nums >= 6
                    }
                    b"gs" => {
                        nivel.asentar();
                        nivel.v.push((op_ini, i, false));
                        true
                    }
                    b"BT" => !std::mem::replace(&mut texto, true),
                    b"ET" => std::mem::replace(&mut texto, false),
                    b"Td" | b"Tm" | b"T*" | b"Tj" | b"TJ" | b"'" => texto,
                    // Fuera de un texto, mover la línea solo deja puesto el interlineado.
                    b"TD" => {
                        fijo(nivel, 0);
                        texto && nums >= 2
                    }
                    b"TL" | b"Tc" | b"Tw" | b"Tz" | b"Ts" => {
                        let k = [b"TL", b"Tc", b"Tw", b"Tz", b"Ts"].iter().position(|t| op == *t).unwrap_or(0);
                        fijo(nivel, k);
                        nums > 0
                    }
                    b"Tf" => {
                        fijo(nivel, 5);
                        nums > 0
                    }
                    b"Tr" => {
                        fijo(nivel, 6);
                        // Los modos que recortan, no.
                        nums == 1 && matches!(v[ultimo], b'0'..=b'3') && !es_regular(v[ultimo + 1])
                    }
                    b"w" | b"J" | b"j" | b"M" | b"d" => {
                        let k = b"wJjMd".iter().position(|t| op[0] == *t).unwrap_or(0);
                        fijo(nivel, 7 + k);
                        nums > 0
                    }
                    b"g" | b"rg" | b"k" | b"cs" => {
                        fijo(nivel, 12);
                        nivel.fijos[13] = (0, 0);
                        true
                    }
                    b"G" | b"RG" | b"K" | b"CS" => {
                        fijo(nivel, 14);
                        nivel.fijos[15] = (0, 0);
                        true
                    }
                    // Sin nombre: los patrones, no.
                    b"sc" | b"scn" => {
                        fijo(nivel, 13);
                        nums > 0 && !v[op_ini..o].contains(&b'/')
                    }
                    b"SC" | b"SCN" => {
                        fijo(nivel, 15);
                        nums > 0 && !v[op_ini..o].contains(&b'/')
                    }
                    b"ri" | b"i" | b"MP" | b"DP" | b"BX" | b"EX" => true,
                    b"BMC" => {
                        marcas.1 += 1;
                        true
                    }
                    // Las capas opcionales (`/OC`), que pueden ocultar lo que llevan dentro, no.
                    b"BDC" => {
                        marcas.1 += 1;
                        let n = v[op_ini + 1..o].iter().take_while(|c| es_regular(**c)).count();
                        let nombre = &v[op_ini + 1..op_ini + 1 + n];
                        v[op_ini] == b'/' && nombre != b"OC" && !nombre.contains(&b'#')
                    }
                    b"EMC" => {
                        if marcas.1 > 0 { marcas.1 -= 1 } else { marcas.0 += 1 }
                        true
                    }
                    _ => false,
                };
                if !vale {
                    return None;
                }
                if matches!(op, b"m" | b"l" | b"c" | b"v" | b"y" | b"re" | b"h") && !abierto {
                    (abierto, path_ini) = (true, op_ini);
                }
                (hay, nums) = (false, 0);
            }
            _ => return None,
        }
    }
    if i != fin || hay || n_corch != 0 || texto || recorta {
        return None;
    }
    if prof == 0
        && cierra == 0
        && !niveles[0].vago
        && niveles[0].v.is_empty()
        && niveles[0].fijos.iter().all(|f| f.0 >= f.1)
    {
        return Some(Resumen { cierra: 0, niveles: vec![(Vec::new(), false)], marcas });
    }
    let mut sal = Vec::with_capacity(prof + 1);
    for (k, n) in niveles[..=prof].iter_mut().enumerate() {
        n.asentar();
        let mut t = if k == 0 { b"Q ".repeat(cierra) } else { b"q ".to_vec() };
        for &(a, b, recorte) in &n.v {
            t.extend_from_slice(&v[a..b]);
            t.extend(if recorte { &b"\nn\n"[..] } else { b"\n" });
        }
        sal.push((t, n.vago));
    }
    Some(Resumen { cierra, niveles: sal, marcas })
}

/// El estado con el que empieza un trozo.
#[derive(Clone)]
struct Arranque {
    estado: Estado,
    pila: Vec<(Estado, bool)>,
    grabado: bool,
}

/// Lo que da un trozo interpretado.
struct Hecho {
    lista: Lista,
    indice: Indice,
    cabecera: Cabecera,
    cola: Trayecto,
    fin: Arranque,
    avisos: Avisos,
}

/// Todo en el mismo hilo: los trozos no se reparten más.
const AQUI: Reparto<'static> = &|n: usize, f: &(dyn Fn(usize) + Sync)| (0..n).for_each(f);

/// Lo que comparten los intérpretes de los trozos.
struct Comun<'a> {
    doc: &'a Documento,
    fuentes: &'a CacheFuentes,
    ocultos: Arc<crate::capas::Ocultos>,
    recursos: Option<Arc<Objeto>>,
    base: Matriz,
    marco: (usize, usize, usize, usize),
}

impl<'a> Comun<'a> {
    fn interprete(&self, a: Arranque, lista: Lista) -> Interprete<'a> {
        let destino = Destino::trozo(self.marco, lista);
        let fuentes = Fuentes::seguir(self.fuentes);
        let mut it = Interprete::con(self.doc, fuentes, AQUI, destino, a.estado, self.base, self.ocultos.clone());
        (it.recursos, it.pila, it.grabado) = (self.recursos.clone(), a.pila, a.grabado);
        it
    }

    /// Interpreta un trozo, que acaba donde `v`. `None` si no se puede aparte.
    fn trozo(&self, a: Arranque, corte: &Corte, v: &[u8], lista: Lista) -> Option<Hecho> {
        let mut it = self.interprete(a, lista);
        it.estado.separar();
        it.pila.iter_mut().for_each(|p| p.0.separar());
        if corte.abierto {
            it.cabecera = Cabecera::Espera;
        }
        if let Some((x, y)) = corte.actual {
            it.trayecto.seguir(it.estado.ctm.aplicar(Punto::new(x, y)));
        }
        it.ejecutar_texto(&v[corte.pos..]).ok()?;
        if it.q_perdidos > 0 {
            return None;
        }
        let lista = std::mem::take(&mut it.destino.lista);
        let indice = if lista.is_empty() { Indice::default() } else { Indice::new(&lista, self.marco.1, self.marco.3) };
        Some(Hecho {
            lista,
            indice,
            cabecera: it.cabecera,
            cola: it.trayecto,
            fin: Arranque { estado: it.estado, pila: it.pila, grabado: it.grabado },
            avisos: it.avisos,
        })
    }
}

impl<'a> Interprete<'a> {
    fn comun(&self) -> Comun<'a> {
        Comun {
            doc: self.doc,
            fuentes: self.fuentes.cache(),
            ocultos: self.ocultos.clone(),
            recursos: self.recursos.clone(),
            base: self.base,
            marco: self.destino.marco,
        }
    }
}

impl Interprete<'_> {
    /// Ejecuta un texto en memoria.
    fn ejecutar_texto(&mut self, v: &[u8]) -> Resultado<()> {
        // La ruta rápida corre directamente sobre él, y solo se copia, por partes, lo que ella no sepa hacer.
        let n = self.ventana(v)?;
        let v = &v[n..];
        self.ejecutar_lector(Lector::con_capacidad(EnMemoria::new(v), 0, (v.len() + 16).min(64 << 10))).map(|_| ())
    }

    /// El contenido de la página: a trozos mientras se pueda, y en secuencia el resto.
    pub fn ejecutar_pagina<O: Origen>(&mut self, mut origen: O) -> Resultado<O> {
        if self.hilos < 2 {
            return self.ejecutar_origen(origen);
        }
        // Los `n` primeros bytes de `buf` están leídos, y por ejecutar desde el corte.
        let (mut buf, mut n) = (Vec::new(), 0);
        let mut corte = Corte { pos: 0, abierto: false, actual: None };
        // Los trozos del path a medias, y si cada uno sigue el último subpath del anterior.
        let mut path: Vec<(Trayecto, bool)> = Vec::new();
        let mut acabado = false;
        let mut vueltas = VUELTAS;
        let mut tuberia = true;
        loop {
            while n < LOTE && !acabado {
                if tuberia && let Some(f) = origen.en_paralelo() {
                    if n - corte.pos > CABEZA_MAXIMA {
                        // Primero, lo que ya se tiene.
                        break;
                    }
                    buf.truncate(n);
                    tuberia = self.ejecutar_tuberia(f, &mut buf, &mut corte, &mut path)?;
                    n = buf.len();
                    continue;
                }
                // Si hay un error, lo verá quien siga en secuencia.
                match origen.anexar(&mut buf, n, n.clamp(64 << 10, LOTE)) {
                    Ok(k) if k > 0 => n += k,
                    _ => acabado = true,
                }
            }
            if n - corte.pos < MINIMO {
                break;
            }
            if !self.ejecutar_trozos(&buf[..n], &mut corte, &mut path)? {
                if vueltas == 0 {
                    break;
                }
                // Un formulario o un patrón al inicio no obliga a interpretar en serie el resto.
                // Un operando puede cruzar el final de buf: el lector ha de ver también el origen.
                vueltas -= 1;
                self.unir(&mut path);
                self.pausa = Pausa::Pedida;
                let previo = Previo { datos: &buf[corte.pos..n], resto: &mut origen };
                let lector = self.ejecutar_hasta(Lector::new(previo, corte.pos as u64))?;
                let parado = std::mem::replace(&mut self.pausa, Pausa::No) == Pausa::Ya;
                if !parado {
                    return Ok(origen);
                }
                // Previo entrega primero todo el prefijo. Si ya lo agotó, la última ventana
                // puede contener bytes del origen que aún no ha consumido el intérprete.
                let fin = lector.posicion();
                let pos = if fin < n as u64 {
                    fin as usize
                } else {
                    let pendientes = lector.ventana().to_vec();
                    n = pendientes.len();
                    buf = pendientes;
                    0
                };
                corte = Corte { pos, abierto: false, actual: None };
                if !self.trayecto.is_empty() || self.recorte.is_some() {
                    break;
                }
                continue;
            }
            if acabado {
                break;
            }
            buf.copy_within(corte.pos..n, 0);
            (n, corte.pos) = (n - corte.pos, 0);
        }
        self.unir(&mut path);
        self.ejecutar_origen(Previo { datos: &buf[corte.pos..n], resto: &mut origen })?;
        Ok(origen)
    }

    /// Pasa al path en curso los trozos que lleva.
    fn unir(&mut self, path: &mut Vec<(Trayecto, bool)>) {
        for (t, sigue) in path.drain(..) {
            self.trayecto.unir(&t, sigue);
        }
    }

    /// Si el estado vigente deja interpretar por trozos.
    fn se_trocea(&self) -> bool {
        !(self.oculta || self.sin_color || self.q_perdidos > 0 || self.estado.texto.recorta())
    }

    /// Ejecuta por trozos lo que pueda de `v` desde un corte, y lo deja donde haya llegado. Da si compensa volver a
    /// intentarlo cuando haya más.
    fn ejecutar_trozos(&mut self, v: &[u8], corte: &mut Corte, path: &mut Vec<(Trayecto, bool)>) -> Resultado<bool> {
        if !self.se_trocea() {
            return Ok(false);
        }
        let por = ((v.len() - corte.pos) / 64).clamp(TROZO.0, TROZO.1);
        let mut cortes = vec![*corte];
        while let Some(c) = buscar(v, cortes[cortes.len() - 1].pos + por) {
            cortes.push(c);
        }
        let trozos = cortes.len() - 1;
        let resumenes: Vec<Mutex<Option<Resumen>>> = (0..trozos).map(|_| Mutex::new(None)).collect();
        (self.reparto)(trozos, &|i| {
            let r = recorrer(v, &cortes[i], cortes[i + 1].pos);
            if let Ok(mut s) = resumenes[i].lock() {
                *s = r;
            }
        });
        let resumenes: Vec<Resumen> = resumenes.into_iter().map_while(|r| r.into_inner().ok()?).collect();
        // Si el resumen es casi todo, no hay nada que ganar.
        let largo: usize = resumenes.iter().flat_map(|r| &r.niveles).map(|n| n.0.len()).sum();
        if resumenes.is_empty() || largo > (cortes[resumenes.len()].pos - corte.pos) / 4 {
            return Ok(false);
        }
        let comun = self.comun();
        // El estado con el que empieza cada trozo.
        let mut a = Arranque { estado: self.estado.clone(), pila: self.pila.clone(), grabado: self.grabado };
        let mut arranques = Vec::with_capacity(resumenes.len());
        let mut guia = comun.interprete(a.clone(), Lista::default());
        for r in &resumenes {
            if a.pila.len() > TOPE_PILA {
                break;
            }
            if r.es_vacio() {
                arranques.push(Mutex::new(Some(a.clone())));
                continue;
            }
            arranques.push(Mutex::new(Some(a)));
            if !guia.resumen(r) {
                break;
            }
            a = Arranque { estado: guia.estado.clone(), pila: guia.pila.clone(), grabado: guia.grabado };
        }
        let buenos = arranques.len();
        let mut i0 = 0;
        while i0 < buenos {
            let n = TANDA.min(buenos - i0);
            let libres = Mutex::new(std::mem::take(&mut self.destino.libres));
            let hechos: Vec<Mutex<Option<Hecho>>> = (0..n).map(|_| Mutex::new(None)).collect();
            (self.reparto)(n, &|k| {
                let Some(a) = arranques[i0 + k].lock().ok().and_then(|mut a| a.take()) else { return };
                let lista = libres.lock().ok().and_then(|mut l| l.pop()).unwrap_or_default();
                let h = comun.trozo(a, &cortes[i0 + k], &v[..cortes[i0 + k + 1].pos], lista);
                if let Ok(mut s) = hechos[k].lock() {
                    *s = h;
                }
            });
            self.destino.libres = libres.into_inner().unwrap_or_default();
            for (k, h) in hechos.into_iter().enumerate() {
                // Si pesaba demasiado o ha fallado, que lo diga el camino normal.
                let Some(h) = h.into_inner().ok().flatten() else { return Ok(false) };
                self.poner_hecho(h, cortes[i0 + k].actual.is_some(), resumenes[i0 + k].marcas, path)?;
                *corte = cortes[i0 + k + 1];
            }
            i0 += n;
        }
        Ok(buenos == trozos)
    }

    /// Pone en la página lo que ha dado un trozo. `sigue`: si continúa el último subpath del anterior.
    fn poner_hecho(
        &mut self,
        h: Hecho,
        sigue: bool,
        (cierra, abre): (usize, usize),
        path: &mut Vec<(Trayecto, bool)>,
    ) -> Resultado<()> {
        if let Cabecera::Hecha(t, relleno, trazo, e) = h.cabecera {
            path.push((t, sigue));
            self.pintar_unido(std::mem::take(path), relleno, trazo, *e)?;
            path.push((h.cola, false));
        } else {
            path.push((h.cola, sigue));
        }
        path.retain(|p| !p.0.is_empty());
        self.destino.anexar(h.lista, h.indice, self.reparto)?;
        (self.estado, self.pila, self.grabado) = (h.fin.estado, h.fin.pila, h.fin.grabado);
        self.avisos.extend(h.avisos);
        self.marcas.truncate(self.marcas.len().saturating_sub(cierra));
        self.marcas.resize(self.marcas.len() + abre, false);
        Ok(())
    }

    /// Como [`Self::ejecutar_trozos`], pero sin esperar a tener el contenido: cada hilo descomprime una pieza, busca
    /// dónde cortarla y la interpreta mientras aún la tiene en la caché. `buf` lleva lo que quedaba por
    /// ejecutar, desde el corte, y al volver lo que queda. Da si se puede seguir así.
    fn ejecutar_tuberia(
        &mut self,
        fuente: &mut FlateParalelo,
        buf: &mut Vec<u8>,
        corte: &mut Corte,
        path: &mut Vec<(Trayecto, bool)>,
    ) -> Resultado<bool> {
        if !self.se_trocea() {
            return Ok(false);
        }
        let comun = self.comun();
        let a = Arranque { estado: self.estado.clone(), pila: self.pila.clone(), grabado: self.grabado };
        let cabeza = BUSCA.max(buf.len() - corte.pos);
        let espera = self.fusion_fina && !self.destino.pintado();
        let Some(obra) = self.destino.prestar(espera) else { return Ok(false) };
        let paso = Mutex::new(Relevo {
            colas: vec![Some(Arc::new((std::mem::take(buf), *corte)))],
            arranques: vec![Some(a)],
            hechos: vec![],
            roto: usize::MAX,
            puestas: 0,
            funde: false,
        });
        let hay = Condvar::new();
        let libres = Mutex::new(std::mem::take(&mut self.destino.libres));
        let libre = |l: Lista| {
            if let Ok(mut v) = libres.lock() {
                v.push(l);
            }
        };
        let piezas = fuente.tuberia(cabeza, &|k, datos| {
            let _aviso = Aviso(&paso, &hay);
            // Lo que falla en `k` lo hará el camino normal, desde el principio de la pieza.
            let romper = |k: usize| {
                if let Ok(mut p) = paso.lock() {
                    p.roto = p.roto.min(k);
                }
                hay.notify_all();
                false
            };
            let Some(fin) = cortar_final(&datos[cabeza..]) else { return romper(k) };
            let resto = datos[cabeza + fin.pos..].to_vec();
            if let Ok(mut p) = paso.lock() {
                poner(&mut p.colas, k + 1, Arc::new((resto, Corte { pos: 0, ..fin })));
            }
            hay.notify_all();
            let Some(cola) = esperar(&paso, &hay, k, |p| p.colas.get(k)?.clone()) else { return false };
            let (previo, corte) = (&cola.0[cola.1.pos..], Corte { pos: 0, ..cola.1 });
            let Some(ini) = cabeza.checked_sub(previo.len()) else { return romper(k) };
            datos[ini..cabeza].copy_from_slice(previo);
            let v = &datos[ini..cabeza + fin.pos];
            let Some(r) = recorrer(v, &corte, v.len()) else { return romper(k) };
            // Si el resumen es casi todo, no hay nada que ganar.
            if r.niveles.iter().map(|n| n.0.len()).sum::<usize>() > v.len() / 4 {
                return romper(k);
            }
            let Some(a) = esperar(&paso, &hay, k, |p| p.arranques.get_mut(k)?.take()) else { return false };
            if a.pila.len() > TOPE_PILA {
                return romper(k);
            }
            if r.es_vacio() {
                if let Ok(mut p) = paso.lock() {
                    poner(&mut p.arranques, k + 1, a.clone());
                }
                hay.notify_all();
            } else {
                let mut guia = comun.interprete(a.clone(), Lista::default());
                if guia.resumen(&r) {
                    let a = Arranque { estado: guia.estado, pila: guia.pila, grabado: guia.grabado };
                    if let Ok(mut p) = paso.lock() {
                        poner(&mut p.arranques, k + 1, a);
                    }
                    hay.notify_all();
                } else {
                    romper(k + 1);
                }
            }
            let lista = libres.lock().ok().and_then(|mut l| l.pop()).unwrap_or_default();
            let Some(h) = comun.trozo(a, &corte, v, lista) else { return romper(k) };
            // Mejor ahora, que la tiene en la caché, que cuando la pidan varias bandas a la vez.
            (0..h.lista.dudosos()).for_each(|i| _ = h.lista.resolver(i));
            let mut seguir = true;
            if let Ok(mut p) = paso.lock() {
                poner(&mut p.hechos, k, (h, r.marcas));
                seguir = p.entregar(&obra);
            }
            obra.avanzar(k, ATRASO, &libre);
            if obra.vivo() > TOPE_LISTA {
                obra.avanzar(k, 0, &libre);
            }
            seguir && obra.vivo() < 4 * TOPE_LISTA
        });
        let p = paso.into_inner().unwrap_or_else(|e| e.into_inner());
        self.destino.libres = libres.into_inner().unwrap_or_default();
        self.destino.devolver(obra, p.funde);
        let mut n = 0;
        for h in p.hechos.into_iter().take(p.roto) {
            let Some((h, marcas)) = h else { break };
            let sigue = p.colas[n].as_ref().is_some_and(|c| c.1.actual.is_some());
            self.poner_hecho(h, sigue, marcas, path)?;
            n += 1;
        }
        if n < piezas {
            fuente.volver(n);
        }
        if let Some(c) = p.colas.into_iter().nth(n).flatten() {
            (*buf, *corte) = Arc::unwrap_or_clone(c);
        }
        Ok(n == piezas && n > 0)
    }

    /// Ejecuta el resumen de un trozo. `false` si no se puede seguir.
    fn resumen(&mut self, r: &Resumen) -> bool {
        // Un `Q` de más no hace nada, y lo que el resumen ha olvidado al verlo sigue puesto.
        if r.cierra > self.pila.len() {
            return false;
        }
        for (t, vago) in &r.niveles {
            if self.ejecutar_texto(t).is_err() {
                return false;
            }
            if *vago {
                self.grabado = true;
                self.estado.recto = false;
            }
        }
        self.destino.lista.vaciar();
        true
    }

    /// Pinta un path hecho a trozos, con el estado que había entonces.
    fn pintar_unido(
        &mut self,
        mut path: Vec<(Trayecto, bool)>,
        relleno: Option<Regla>,
        trazo: bool,
        estado: Estado,
    ) -> Resultado<()> {
        let ahora = std::mem::replace(&mut self.estado, estado);
        let subs: usize = path.iter().map(|p| p.0.subs.len()).sum();
        if relleno.is_none() && trazo && subs > 2 * SUBS_TRAZO && self.trazo_simple() {
            // Que cada trozo empiece un subpath.
            for k in (1..path.len()).rev() {
                let (a, b) = path.split_at_mut(k);
                if b[0].1 {
                    a[k - 1].0.completar(&mut b[0].0);
                    b[0].1 = false;
                }
            }
            path.retain(|p| !p.0.is_empty());
            let n = path.len();
            for (k, (t, _)) in path.iter_mut().enumerate() {
                if k + 1 < n { t.cerrar_trozo() } else { t.terminar() }
            }
            self.trazar_repartido(&path)?;
        } else {
            for (t, sigue) in path {
                self.trayecto.unir(&t, sigue);
            }
            self.pintar(relleno, trazo)?;
        }
        self.estado = ahora;
        Ok(())
    }

    /// Traza entre todos los hilos un path opaco con muchísimos subpaths, en los mismos grupos que
    /// [`Interprete::trazar_path`].
    fn trazar_repartido(&mut self, path: &[(Trayecto, bool)]) -> Resultado<()> {
        // El primer subpath de cada trozo, contados todos seguidos.
        let mut ini = vec![0];
        for (t, _) in path {
            ini.push(ini[ini.len() - 1] + t.subs.len());
        }
        let total = ini[path.len()];
        let grupos = total.div_ceil(SUBS_TRAZO);
        // Agrupar hasta 4 bloques por tarea reduce barreras, listas e índices manteniendo
        // intacto el tamaño `SUBS_TRAZO` de cada operación trazada.
        let por_tarea = if grupos > TANDA { (grupos.div_ceil(TANDA)).min(4) } else { 1 };
        let tareas = grupos.div_ceil(por_tarea);
        // La memoria de trabajo, que pasa de una tarea a otra.
        let talleres: Mutex<Vec<(Taller, Trayecto, Trayecto)>> = Mutex::default();
        let (_, y0, _, alto) = self.destino.marco;
        let mut t0 = 0;
        while t0 < tareas {
            let n = TANDA.min(tareas - t0);
            let libres = Mutex::new(std::mem::take(&mut self.destino.libres));
            let hechos: Vec<Mutex<(Lista, Indice)>> = (0..n).map(|_| Mutex::default()).collect();
            let e = &self.estado;
            (self.reparto)(n, &|k| {
                let mut lista = libres.lock().ok().and_then(|mut l| l.pop()).unwrap_or_default();
                let (mut taller, mut poli, mut junto) = talleres.lock().ok().and_then(|mut t| t.pop()).unwrap_or_default();
                let g_ini = (t0 + k) * por_tarea;
                let g_fin = (g_ini + por_tarea).min(grupos);
                for g in g_ini..g_fin {
                    let (a, b) = (g * SUBS_TRAZO, ((g + 1) * SUBS_TRAZO).min(total));
                    let p = ini.partition_point(|&i| i <= a) - 1;
                    poli.vaciar();
                    junto.vaciar();
                    let (t, r) = if b <= ini[p + 1] {
                        (&path[p].0, a - ini[p]..b - ini[p])
                    } else {
                        for (q, (t, _)) in path.iter().enumerate().skip(p) {
                            let (x, y) = (a.max(ini[q]), b.min(ini[q + 1]));
                            if x < y {
                                junto.copiar(t, x - ini[q]..y - ini[q]);
                            }
                        }
                        (&junto, 0..b - a)
                    };
                    let f = trazar(t, r, &e.ctm, &e.pluma, &e.visible, &mut taller, &mut poli);
                    if f > 0.0 && !poli.marcado() {
                        marcar_anillos_sueltos(&mut poli, &e.ctm);
                    }
                    if f > 0.0
                        && let Some(geo) = lista.geo(&poli, Regla::NoNulo)
                    {
                        lista.ops.push(Op::Pintar(geo, Tinta::lisa(e.trazo.rgb, e.alfa_trazo * f as f32)));
                    }
                }
                if let Ok(mut t) = talleres.lock() {
                    t.push((taller, poli, junto));
                }
                let indice = if lista.is_empty() { Indice::default() } else { Indice::new(&lista, y0, alto) };
                if let Ok(mut s) = hechos[k].lock() {
                    *s = (lista, indice);
                }
            });
            self.destino.libres = libres.into_inner().unwrap_or_default();
            for h in hechos {
                let (l, i) = h.into_inner().unwrap_or_default();
                if !l.is_empty() {
                    self.destino.anexar(l, i, self.reparto)?;
                }
            }
            t0 += n;
        }
        Ok(())
    }
}

#[inline]
fn giro_pts(a: Punto, b: Punto, c: Punto) -> f64 {
    let u = (b.x - a.x) * (c.y - a.y);
    let v = (b.y - a.y) * (c.x - a.x);
    // Ante cancelación o desbordamiento no podemos certificar de qué lado cae.
    let g = u - v;
    if g.abs() > 8.0 * f64::EPSILON * (u.abs() + v.abs()) + f64::MIN_POSITIVE {
        g
    } else {
        0.0
    }
}

#[inline]
fn lados_se_tocan(a0: Punto, a1: Punto, b0: Punto, b1: Punto) -> bool {
    if a0.x.max(a1.x) < b0.x.min(b1.x)
        || b0.x.max(b1.x) < a0.x.min(a1.x)
        || a0.y.max(a1.y) < b0.y.min(b1.y)
        || b0.y.max(b1.y) < a0.y.min(a1.y)
    {
        return false;
    }
    let (s, t) = (giro_pts(a0, a1, b0), giro_pts(a0, a1, b1));
    let (u, v) = (giro_pts(b0, b1, a0), giro_pts(b0, b1, a1));
    !(s * t > 0.0 || u * v > 0.0)
}

/// Comprueba si un contorno de hasta 24 puntos es simple (sin autointersecciones) y devuelve el doble
/// de su área con signo (negativa si vueltas = +1 con y hacia abajo). Tolera vértices colineales
/// introducidos en los lados rectos, incluso tras una rotación en coma flotante.
fn simple_con_area(p: &[Punto]) -> Option<f64> {
    const TOPE: usize = 24;
    let m = p.len();
    if !(3..=TOPE).contains(&m) {
        return None;
    }
    let mut lados = [(Punto::default(), Punto::default()); TOPE];
    let mut n = 0usize;
    let mut a = p[m - 1];
    let p0 = p[0];
    let mut area = 0.0f64;
    let mut magnitud = 0.0;
    for &b in p {
        if !b.es_finito() {
            return None;
        }
        if a != b {
            let u = (a.x - p0.x) * (b.y - p0.y);
            let v = (b.x - p0.x) * (a.y - p0.y);
            area += u - v;
            magnitud += u.abs() + v.abs();
            lados[n] = (a, b);
            n += 1;
        }
        a = b;
    }
    if n < 3 || !area.is_finite() || area.abs() <= 64.0 * f64::EPSILON * magnitud + f64::MIN_POSITIVE {
        return None;
    }
    let lados = &lados[..n];
    for i in 0..n {
        let (a0, a1) = lados[i];
        let (b0, b1) = lados[if i + 1 == n { 0 } else { i + 1 }];
        let avanza =
            (a0.x < b0.x && b0.x < b1.x) || (a0.x > b0.x && b0.x > b1.x) || (a0.y < b0.y && b0.y < b1.y) || (a0.y > b0.y && b0.y > b1.y);
        if !avanza && giro_pts(a0, a1, b1) == 0.0 {
            return None;
        }
        for (j, &(c0, c1)) in lados.iter().enumerate().skip(i + 2) {
            if i == 0 && j == n - 1 {
                continue;
            }
            if lados_se_tocan(a0, a1, c0, c1) {
                return None;
            }
        }
    }
    Some(area)
}

/// Demuestra exactamente (teorema de la curva de Jordan) que el contorno simple `dentro` queda enteramente
/// contenido en el interior del contorno simple `fuera`: sus bordes no se tocan y un vértice de `dentro`
/// cae dentro de `fuera`.
fn anillo_contenido(fuera: &[Punto], dentro: &[Punto]) -> bool {
    let nf = fuera.len();
    let nd = dentro.len();
    for i in 0..nf {
        let (a0, a1) = (fuera[i], fuera[if i + 1 == nf { 0 } else { i + 1 }]);
        if a0 == a1 {
            continue;
        }
        for j in 0..nd {
            let (b0, b1) = (dentro[j], dentro[if j + 1 == nd { 0 } else { j + 1 }]);
            if b0 != b1 && lados_se_tocan(a0, a1, b0, b1) {
                return false;
            }
        }
    }
    // Un vértice de `dentro` dentro de `fuera` por paridad de cruces del rayo hacia -x.
    let v = dentro[0];
    let mut cruces = 0i32;
    for i in 0..nf {
        let (a, b) = (fuera[i], fuera[if i + 1 == nf { 0 } else { i + 1 }]);
        if (a.y <= v.y) != (b.y <= v.y) {
            let baja = b.y > a.y;
            let g = giro_pts(a, b, v);
            if g == 0.0 {
                return false;
            }
            if (g < 0.0) == baja {
                cruces += if baja { 1 } else { -1 };
            }
        }
    }
    cruces != 0
}

/// En un trazo girado de anillos simples disjuntos, las cajas alineadas con los ejes del dispositivo pueden
/// solaparse aunque los anillos no se toquen. Comprobando la separación en los ejes de `ctm` (transformación afín
/// invertible) y la inclusión de cada anillo interior en su exterior se demuestra de forma exacta que el path entero
/// es simple (vueltas 0 o `w` en todo el plano), evitando el escáner general con detección de cruces.
pub(crate) fn marcar_anillos_sueltos(poli: &mut Trayecto, ctm: &Matriz) {
    let n = poli.subs.len();
    if n < 2 || !n.is_multiple_of(2) || (ctm.b == 0.0 && ctm.c == 0.0) {
        return;
    }
    let Some(inv) = (Matriz { e: 0.0, f: 0.0, ..*ctm }).inversa() else {
        return;
    };
    let mut fila = raster::Caja::VACIA;
    let mut resto = raster::Caja::VACIA;
    let mut por_columnas: Option<bool> = None;
    let mut vueltas = 0i8;
    for k in (0..n).step_by(2) {
        let (i0, f0, _) = poli.subs[k];
        let (i1, f1, _) = poli.subs[k + 1];
        let p0 = &poli.puntos[i0..f0];
        let p1 = &poli.puntos[i1..f1];
        let (Some(a0), Some(a1)) = (simple_con_area(p0), simple_con_area(p1)) else {
            return;
        };
        if a0 * a1 >= 0.0 {
            return;
        }
        let (fuera, a_fuera, dentro) = if a0.abs() > a1.abs() { (p0, a0, p1) } else { (p1, a1, p0) };
        let w = if a_fuera < 0.0 { 1i8 } else { -1i8 };
        if vueltas == 0 {
            vueltas = w;
        } else if vueltas != w {
            return;
        }
        if !anillo_contenido(fuera, dentro) {
            return;
        }
        let mut c = raster::Caja::VACIA;
        // Ampliar por el error de ambos productos y su suma, incluso si se cancelan.
        let mut magnitud = 0.0_f64;
        for &p in fuera {
            let q = inv.vector(p);
            if !q.es_finito() {
                return;
            }
            magnitud = magnitud.max(p.x.abs()).max(p.y.abs());
            c.meter(q);
        }
        let escala = inv.a.abs().max(inv.b.abs()).max(inv.c.abs()).max(inv.d.abs());
        c = c.crecer(8.0 * f64::EPSILON * (escala * magnitud) + f64::MIN_POSITIVE);
        if c.es_vacia() || c.toca(&resto) || c.toca(&fila) {
            return;
        }
        if fila.es_vacia() {
            fila = c;
            continue;
        }
        let misma_fila = c.y0 < fila.y1 && c.y1 > fila.y0;
        let sigue = if *por_columnas.get_or_insert(!misma_fila) {
            c.x0 < fila.x1 && c.x1 > fila.x0
        } else {
            misma_fila
        };
        if sigue {
            fila = fila.unir(&c);
        } else {
            resto = resto.unir(&fila);
            fila = c;
        }
    }
    if vueltas != 0 {
        poli.marcar(0..n, vueltas);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corte_cero() -> Corte {
        Corte { pos: 0, abierto: false, actual: None }
    }

    #[test]
    fn anillos_girados_solo_si_estan_separados_y_con_hueco() {
        let m = Matriz {
            a: 1.0,
            b: 1.0,
            c: -1.0,
            d: 1.0,
            ..Matriz::default()
        };
        let anillos = |paso: f64, borde: f64, invertir: bool| {
            let mut t = Trayecto::new();
            for x in [0.0, paso] {
                for (r, vuelta) in [(2.0, false), (borde, invertir)] {
                    let mut p = [(-r, -r), (r, -r), (r, r), (-r, r)];
                    if vuelta {
                        p.reverse();
                    }
                    t.poligono(p.map(|(u, v)| m.aplicar(Punto::new(x + u, v))));
                }
            }
            marcar_anillos_sueltos(&mut t, &m);
            t
        };
        let t = anillos(5.0, 1.0, true);
        assert!(t.marcado());
        assert_eq!(t.vueltas(0), -1);
        assert!(!anillos(4.0, 1.0, true).marcado());
        assert!(!anillos(3.0, 1.0, true).marcado());
        assert!(!anillos(5.0, 2.0, true).marcado());
        assert!(!anillos(5.0, 1.0, false).marcado());
        assert!(!anillos(5.0, f64::NAN, true).marcado());
        assert!(simple_con_area(&[Punto::default(); 25]).is_none());
    }

    #[test]
    fn resumen_de_color_y_cierre_respeta_delimitadores() {
        let v = b"0.3\tscn\r0.4 SCN 1 1 m 2 2 l h f* 0.6 sc 0.7 SC";
        let r = recorrer(v, &corte_cero(), v.len()).expect("resumen");
        assert_eq!(r.niveles[0].0, b"0.6 sc\n0.7 SC\n");
        for malo in [&b"1 1 m 2 2 l hola"[..], b"/P 0.5 scn", b"0.7 SCNx"] {
            assert!(recorrer(malo, &corte_cero(), malo.len()).is_none());
        }
    }

    #[test]
    fn recorrer_atajos_y_numeros_validos() {
        let v = b"10 -20.5 m +.5 -.25 l 0 0 1 1 v 2 2 3 3 y 1 2 3 4 5 6 c h 0 0 10 10 re f 1 2 m 3 4 l S";
        let r = recorrer(v, &corte_cero(), v.len()).expect("resumen válido");
        assert!(r.es_vacio());
    }

    #[test]
    fn recorrer_rechaza_numeros_invalidos_y_operandos_insuficientes() {
        for malo in [
            &b"1..2 3 m"[..],
            b"1.2.3 4 m",
            b"123abc 4 m",
            b". 4 m",
            b"- 4 m",
            b"1-2 4 m",
            b"1234567890123456789012345678901 1 m",
            b"1 m",
            b"1 2 3 re",
            b"1 2 3 4 5 c",
        ] {
            assert!(recorrer(malo, &corte_cero(), malo.len()).is_none(), "esperaba None en {:?}", String::from_utf8_lossy(malo));
        }
    }

    #[test]
    fn recorrer_recorte_con_atajo_pintar() {
        let v = b"0 0 10 10 re W n";
        let r = recorrer(v, &corte_cero(), v.len()).expect("resumen con recorte");
        assert!(!r.es_vacio());
        assert_eq!(r.niveles.len(), 1);
        assert!(r.niveles[0].0.starts_with(b"0 0 10 10 re W "));
    }

    #[test]
    fn recorrer_texto_y_cadenas_escapadas() {
        let v = b"BT/F1 12.5 Tf 1 0 0 1 10 20 Tm[(hola \\(ok\\)) -5 (fin)] TJ 0 -14 Td(x) Tj ET";
        let r = recorrer(v, &corte_cero(), v.len()).expect("resumen de texto");
        assert_eq!(r.niveles.len(), 1);
        assert_eq!(r.niveles[0].0, b"/F1 12.5 Tf\n");
    }
}
