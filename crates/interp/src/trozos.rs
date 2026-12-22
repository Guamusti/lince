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
use crate::grabar::{Destino, TOPE_LISTA, Vigentes};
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
    /// Las que ya han dado su lista para pintar, y lo que dejan.
    puestas: usize,
    vigentes: Vigentes,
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
                self.vigentes.pasar(&l, &i);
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
        if v[fin] == b' ' || v[fin] == b'\n' {
            let pos = fin + 1;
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
    // Listas y diccionarios abiertos: el carácter que cierra cada uno.
    let mut corchetes: Vec<u8> = Vec::new();
    let mut marcas = (0, 0);
    // El path a medias: si lo hay, si empezó antes del trozo y dónde.
    let (mut abierto, mut antes, mut path_ini) = (ini.abierto, ini.abierto, 0);
    let mut recorta = false;
    let mut texto = false;
    while i < fin {
        let c = v[i];
        if blanco(c) {
            i += 1;
            continue;
        }
        if !hay && c != b'%' {
            (op_ini, hay) = (i, true);
        }
        match c {
            b'0'..=b'9' | b'-' | b'+' | b'.' => {
                ultimo = i;
                let (mut puntos, mut cifras) = ((c == b'.') as u32, c.is_ascii_digit() as u32);
                i += 1;
                while i < fin {
                    let d = v[i];
                    if d.is_ascii_digit() {
                        cifras += 1;
                    } else if d == b'.' {
                        puntos += 1;
                    } else if es_regular(d) {
                        return None;
                    } else {
                        break;
                    }
                    i += 1;
                }
                if puntos > 1 || cifras == 0 || cifras > 30 {
                    return None;
                }
                nums += corchetes.is_empty() as usize;
            }
            b'/' => {
                i += 1;
                while i < fin && es_regular(v[i]) {
                    i += 1;
                }
            }
            b'(' => {
                let mut n = 0;
                loop {
                    match v.get(i)? {
                        b'\\' => i += 1,
                        b'(' => n += 1,
                        b')' => n -= 1,
                        _ => {}
                    }
                    i += 1;
                    if n == 0 {
                        break;
                    }
                }
            }
            b'<' if v.get(i + 1) == Some(&b'<') => {
                corchetes.push(b'>');
                i += 2;
            }
            b'>' if v.get(i + 1) == Some(&b'>') && corchetes.last() == Some(&b'>') => {
                corchetes.pop();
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
                corchetes.push(b']');
                i += 1;
            }
            b']' if corchetes.last() == Some(&b']') => {
                corchetes.pop();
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
            b'a'..=b'z' | b'A'..=b'Z' | b'\'' if corchetes.is_empty() => {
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
    if i != fin || hay || !corchetes.is_empty() || texto || recorta {
        return None;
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
        let indice = Indice::new(&lista, self.marco.1, self.marco.3);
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
                if !acabado || vueltas == 0 {
                    break;
                }
                // Lo que ha parado los trozos suele ser un `Do`: en secuencia hasta el siguiente, y otra vez a trozos.
                vueltas -= 1;
                self.unir(&mut path);
                self.pausa = Pausa::Pedida;
                let v = &buf[corte.pos..n];
                let lector = Lector::con_capacidad(EnMemoria::new(v), corte.pos as u64, v.len() + 16);
                let fin = self.ejecutar_hasta(lector)?.1;
                let parado = std::mem::replace(&mut self.pausa, Pausa::No) == Pausa::Ya;
                corte = Corte { pos: (fin as usize).min(n), abierto: false, actual: None };
                if !parado {
                    corte.pos = n;
                    break;
                }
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
        let espera = self.fusion_fina && self.destino.capa.is_none();
        let Some((mut capa, habia, previas)) = self.destino.ceder() else { return Ok(false) };
        let talleres = self.destino.talleres();
        let mut obra = Obra::new(&mut capa, &talleres, espera);
        let mut vigentes = Vigentes::default();
        for l in previas {
            vigentes.pasar(&l.0, &l.1);
            obra.poner(l);
        }
        let paso = Mutex::new(Relevo {
            colas: vec![Some(Arc::new((std::mem::take(buf), *corte)))],
            arranques: vec![Some(a)],
            hechos: vec![],
            roto: usize::MAX,
            puestas: 0,
            vigentes,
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
        let sin_pintar = obra.intacta();
        if sin_pintar.is_none() {
            obra.acabar(self.reparto, &libre);
        }
        self.destino.libres = libres.into_inner().unwrap_or_default();
        let capa = (habia || sin_pintar.is_none()).then_some(capa);
        self.destino.retomar(capa, sin_pintar, &p.vigentes, p.funde);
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
        // La memoria de trabajo, que pasa de un grupo a otro.
        let talleres: Mutex<Vec<(Taller, Trayecto, Trayecto)>> = Mutex::default();
        let (_, y0, _, alto) = self.destino.marco;
        let mut g0 = 0;
        while g0 < grupos {
            let n = TANDA.min(grupos - g0);
            let libres = Mutex::new(std::mem::take(&mut self.destino.libres));
            let hechos: Vec<Mutex<(Lista, Indice)>> = (0..n).map(|_| Mutex::default()).collect();
            let e = &self.estado;
            (self.reparto)(n, &|k| {
                let mut lista = libres.lock().ok().and_then(|mut l| l.pop()).unwrap_or_default();
                let (a, b) = ((g0 + k) * SUBS_TRAZO, ((g0 + k + 1) * SUBS_TRAZO).min(total));
                let p = ini.partition_point(|&i| i <= a) - 1;
                let (mut taller, mut poli, mut junto) = talleres.lock().ok().and_then(|mut t| t.pop()).unwrap_or_default();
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
                if f > 0.0
                    && let Some(g) = lista.geo(&poli, Regla::NoNulo)
                {
                    lista.ops.push(Op::Pintar(g, Tinta::lisa(e.trazo.rgb, e.alfa_trazo * f as f32)));
                }
                if let Ok(mut t) = talleres.lock() {
                    t.push((taller, poli, junto));
                }
                let indice = Indice::new(&lista, y0, alto);
                if let Ok(mut s) = hechos[k].lock() {
                    *s = (lista, indice);
                }
            });
            self.destino.libres = libres.into_inner().unwrap_or_default();
            for h in hechos {
                let (l, i) = h.into_inner().unwrap_or_default();
                self.destino.anexar(l, i, self.reparto)?;
            }
            g0 += n;
        }
        Ok(())
    }
}
