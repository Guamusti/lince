//! Inflate en paralelo de streams grandes, sin saber nada de cómo se comprimieron.
//!
//! La entrada se parte en trozos iguales. En cada uno se busca el primer sitio que pueda ser el comienzo de un
//! bloque y se decodifica desde ahí sin conocer los 32 KB anteriores: lo que se copia de ellos queda apuntado
//! con marcas (256 + su posición en la ventana). Después, en orden, se comprueba que cada trozo empieza
//! justo donde acaba el anterior; los que casan se completan con la ventana de verdad, y desde el primero que no
//! casa se vuelve a empezar. El primer trozo de cada tanda siempre va sobre seguro, así que el resultado es
//! exactamente el de decodificar en secuencia. Si no compensa (bloques enormes, o de los que no se
//! reconocen, o salida desmesurada), se sigue en secuencia.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::inflador::{Inflador, MARGEN, Paso, RESGUARDO, VENTANA};
use crate::{ErrorFiltro, Flate, Origen, alargar};

/// Lee a partir de una posición y dice cuántos bytes puso.
pub type LeerEn = Arc<dyn Fn(u64, &mut [u8]) -> usize + Send + Sync>;
/// Reparte `n` tareas entre hilos y espera a que acaben.
pub type Repartir = Arc<dyn Fn(usize, &(dyn Fn(usize) + Sync)) + Send + Sync>;

/// Entrada de cada trozo.
const TROZO: usize = 1 << 19;
const TROZO_MINIMO: usize = 1 << 17;
/// Entrada de cada trozo en [`FlateParalelo::tuberia`]: que lo que sale quepa en la caché de un hilo.
const PIEZA: usize = 1 << 18;
/// Lo que se reserva de más, como mucho, al leer un stream entero.
const MARGEN_ENTERO: u128 = 256 << 20;
/// Lo que se lee de más de cada vez para acabar el último bloque.
const EXTRA: usize = 1 << 17;
/// Sitio para la salida de un trozo con el que se empieza.
const SALIDA: usize = 4 << 20;
/// Holgura fija al reservar la salida de una tanda.
const SITIO_DE_MAS: usize = 1 << 20;
/// Lo que se reserva como mucho para una tanda antes de saber qué sale.
const TOPE_SITIO: usize = 256 << 20;
/// Salida de un trozo a partir de la que no compensa.
const TOPE_SALIDA: usize = 24 << 20;
/// Desde qué tamaño comprimido merece la pena.
pub const MINIMO: u64 = 1 << 19;

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
enum Como {
    /// No se ha podido empezar.
    #[default]
    Nada,
    /// Acaba entre dos bloques.
    Bien,
    /// Acaba el stream: por su final, o porque ahí se corta o se estropea.
    Fin,
    /// Salía demasiado.
    Desmesurado,
}

struct Trozo {
    e: Vec<u8>,
    /// Celdas con marcas; las primeras son la ventana desconocida.
    marcas: Vec<u16>,
    nm: usize,
    /// Lo que sigue cuando ya no quedan marcas a la vista; las `v8` primeras son su ventana.
    bytes: Vec<u8>,
    v8: usize,
    n8: usize,
    /// Bits de la entrada en que empieza y acaba.
    ini: u64,
    fin: u64,
    como: Como,
    inf: Inflador,
    /// Donde se completa en [`FlateParalelo::tuberia`].
    sal: Vec<u8>,
}

impl Trozo {
    fn new() -> Trozo {
        Trozo {
            e: vec![],
            marcas: vec![],
            nm: 0,
            bytes: vec![],
            v8: 0,
            n8: 0,
            ini: 0,
            fin: 0,
            como: Como::Nada,
            inf: Inflador::new(),
            sal: vec![],
        }
    }

    fn salida(&self) -> usize {
        self.nm.saturating_sub(VENTANA) + (self.n8 - self.v8)
    }

    /// Alarga la entrada, que empieza en `base`. Da si ya llega al final.
    fn leer(&mut self, leer: &LeerEn, base: u64, largo: u64, n: usize) -> bool {
        let hay = self.e.len();
        let n = (largo - base - hay as u64).min(n as u64) as usize;
        self.e.resize(hay + n, 0);
        let mut k = 0;
        while k < n {
            match leer(base + (hay + k) as u64, &mut self.e[hay + k..]) {
                0 => break,
                l => k += l,
            }
        }
        self.e.truncate(hay + k);
        k < n || base + self.e.len() as u64 >= largo
    }

    /// Decodifica desde `desde` (bit exacto si se da la ventana; si no, el primer bloque que haya a partir
    /// de ahí) hasta el primer bloque reconocible después de `hasta`.
    fn decodificar(&mut self, leer: &LeerEn, desde: u64, hasta: u64, largo: u64, ventana: Option<&[u8]>) {
        let base = desde / 8;
        self.e.clear();
        (self.nm, self.n8, self.v8, self.como) = (0, 0, 0, Como::Nada);
        let mut todo = self.leer(leer, base, largo, (hasta - base) as usize + EXTRA);
        let mut pos = 0;
        let mut bit = (desde - base * 8) as usize;
        let tope_busca = ((hasta - base) as usize * 8).min(self.e.len() * 8);
        // Tamaño inicial proporcional al trozo comprimido: evita reservar 12 MB por trozos de 200 KB.
        let inicio = (((hasta - base) as usize).saturating_mul(2) + VENTANA + MARGEN).clamp(128 << 10, SALIDA);
        loop {
            if let Some(v) = ventana {
                self.inf.empezar(&self.e, bit, &mut pos);
                self.v8 = v.len();
                self.n8 = v.len();
                ampliar(&mut self.bytes, 0, inicio);
                self.bytes[..v.len()].copy_from_slice(v);
            } else {
                let Some(b) = buscar(&self.e, bit, tope_busca) else { return };
                bit = b;
                self.inf.empezar(&self.e, bit, &mut pos);
                ampliar(&mut self.marcas, 0, inicio);
                self.marcas[..VENTANA].iter_mut().zip(256..).for_each(|(m, v)| *m = v);
                self.nm = VENTANA;
                (self.n8, self.v8) = (0, 0);
            }
            let mut bloques = 0;
            let con_marcas = |t: &Trozo| t.v8 == 0 && ventana.is_none();
            let como = loop {
                let r = if con_marcas(self) {
                    self.inf.avanzar(&self.e, &mut pos, todo, &mut self.marcas, &mut self.nm)
                } else {
                    self.inf.avanzar(&self.e, &mut pos, todo, &mut self.bytes, &mut self.n8)
                };
                match r {
                    Err(_) => break if bloques == 0 && ventana.is_none() { Como::Nada } else { Como::Fin },
                    Ok(Paso::Fin) => break Como::Fin,
                    Ok(Paso::Falta) if todo => break Como::Fin,
                    Ok(Paso::Falta) => todo = self.leer(leer, base, largo, EXTRA),
                    Ok(Paso::Lleno) => {
                        if self.salida() > TOPE_SALIDA {
                            break Como::Desmesurado;
                        }
                        if con_marcas(self) {
                            let n = self.marcas.len() * 2;
                            ampliar(&mut self.marcas, self.nm, n);
                        } else {
                            let n = self.bytes.len() * 2;
                            ampliar(&mut self.bytes, self.n8, n);
                        }
                    }
                    Ok(Paso::Bloque) => {
                        bloques += 1;
                        let b = self.inf.bit(pos);
                        if b as u64 + base * 8 >= hasta * 8 && parece_bloque(&self.e, b) {
                            break Como::Bien;
                        }
                        if con_marcas(self) && self.marcas[self.nm - VENTANA..self.nm].iter().all(|&m| m < 256) {
                            // Ya no se puede copiar nada desconocido.
                            ampliar(&mut self.bytes, 0, inicio);
                            self.bytes.iter_mut().zip(&self.marcas[self.nm - VENTANA..self.nm]).for_each(|(b, &m)| *b = m as u8);
                            (self.v8, self.n8) = (VENTANA, VENTANA);
                        }
                    }
                }
            };
            if como == Como::Nada && ventana.is_none() {
                // No era un bloque: se sigue buscando.
                bit += 1;
                continue;
            }
            self.como = como;
            self.ini = base * 8 + bit as u64;
            self.fin = base * 8 + self.inf.bit(pos) as u64;
            return;
        }
    }

    /// Escribe la salida con la ventana de verdad.
    fn completar(&self, tabla: &Tabla, sal: &mut [u8]) {
        let m = &self.marcas[VENTANA.min(self.nm)..self.nm];
        let (a, b) = sal.split_at_mut(m.len());
        // De cuatro en cuatro celdas: una carga y una escritura para todas.
        let (ma, ra) = a.as_chunks_mut::<4>();
        let (mm, rm) = m.as_chunks::<4>();
        for (s, &[a, b, c, d]) in ma.iter_mut().zip(mm) {
            let v = a as u64 | (b as u64) << 16 | (c as u64) << 32 | (d as u64) << 48;
            let de = |i: u32| tabla[(v >> i) as u16 as usize] as u32;
            *s = (de(0) | de(16) << 8 | de(32) << 16 | de(48) << 24).to_le_bytes();
        }
        ra.iter_mut().zip(rm).for_each(|(s, &m)| *s = tabla[m as usize]);
        b.copy_from_slice(&self.bytes[self.v8..self.n8]);
    }

    /// Los últimos bytes de la salida, precedida de la ventana de `tabla`, a la ventana siguiente.
    fn ventana(&self, tabla: &Tabla, v: &mut Vec<u8>) {
        if self.nm == 0 || self.v8 > 0 {
            // La ventana de los bytes ya son bytes de verdad.
            *v = self.bytes[self.n8.saturating_sub(VENTANA)..self.n8].to_vec();
        } else {
            *v = self.marcas[self.nm - VENTANA..self.nm].iter().map(|&m| tabla[m as usize]).collect();
        }
    }
}

/// Qué byte es cada celda: los 256 suyos y la ventana detrás. Es así de larga para no tener que comprobar el índice.
type Tabla = [u8; 1 << 16];

fn tabla_vacia() -> Box<Tabla> {
    let mut t = Box::new([0; 1 << 16]);
    t.iter_mut().zip(0..=255).for_each(|(t, i)| *t = i);
    t
}

/// Pone en la tabla los últimos bytes que han salido, que pueden ser menos que una ventana.
fn poner(tabla: &mut Tabla, v: &[u8]) {
    let (cero, resto) = tabla[256..256 + VENTANA].split_at_mut(VENTANA - v.len());
    cero.fill(0);
    resto.copy_from_slice(v);
}

/// Alarga un búfer hasta `largo`. Solo conserva los `n` primeros: lo demás queda a cero sin tocarlo, y así no
/// ocupa memoria hasta que se escribe.
fn ampliar<T: Copy + Default>(v: &mut Vec<T>, n: usize, largo: usize) {
    if v.len() < largo {
        let mut nuevo = vec![T::default(); largo];
        nuevo[..n].copy_from_slice(&v[..n]);
        *v = nuevo;
    }
}

/// Los 64 bits que hay a partir de un bit (los de más allá del final, ceros; al menos 57 de fiar).
#[inline]
fn bits_en(e: &[u8], bit: usize) -> u64 {
    let p = bit / 8;
    let mut b = [0; 8];
    match e.get(p..p + 8) {
        Some(s) => b.copy_from_slice(s),
        None => b.iter_mut().zip(e.get(p..).unwrap_or(&[])).for_each(|(b, &e)| *b = e),
    }
    u64::from_le_bytes(b) >> (bit % 8)
}

/// Si en ese bit hay una cabecera de bloque dinámico, no último y con el primer código completo.
fn parece_bloque(e: &[u8], bit: usize) -> bool {
    let v = bits_en(e, bit);
    if v & 7 != 4 || v >> 3 & 31 > 29 || v >> 8 & 31 > 29 {
        return false;
    }
    // Longitudes de tres bits: los códigos tienen que llenar el árbol entero.
    let n = 3 * ((v >> 13 & 15) as u32 + 4);
    let w = u128::from(v >> 17 & ((1 << 39) - 1)) | u128::from(bits_en(e, bit + 56)) << 39;
    let w = w as u64 & (!0 >> (64 - n));
    let de = |i: u32| CUATRO[(w >> i) as usize % 4096] as u32;
    de(0) + de(12) + de(24) + de(36) + de(48) == 128
}

/// Cuánto árbol, de 128, llenan cuatro longitudes de tres bits.
const CUATRO: [u16; 4096] = {
    let mut t = [0; 4096];
    let mut i = 0;
    while i < 4096 {
        let mut k = 0;
        while k < 12 {
            t[i] += (128 >> (i >> k & 7)) & 127;
            k += 3;
        }
        i += 1;
    }
    t
};

/// El primer bit de `desde..hasta` donde puede empezar un bloque dinámico.
fn buscar(e: &[u8], desde: usize, hasta: usize) -> Option<usize> {
    let mut b = desde;
    while b < hasta {
        // Lo que pide `parece_bloque` de los 13 primeros bits, mirado en 40 sitios a la vez.
        let v = bits_en(e, b);
        let mut m = !v & !(v >> 1) & v >> 2;
        m &= !(v >> 4 & v >> 5 & v >> 6 & v >> 7) & !(v >> 9 & v >> 10 & v >> 11 & v >> 12) & ((1 << 40) - 1);
        while m != 0 {
            let i = b + m.trailing_zeros() as usize;
            if i >= hasta {
                return None;
            }
            if parece_bloque(e, i) {
                return Some(i);
            }
            m &= m - 1;
        }
        b += 40;
    }
    None
}

/// Lo que pasa de un trozo al siguiente en [`FlateParalelo::tuberia`].
struct Turno {
    /// A qué trozo le toca.
    toca: usize,
    bit: u64,
    ventana: Vec<u8>,
    /// El bit y la ventana con los que ha empezado cada pieza.
    previos: Vec<(u64, Vec<u8>)>,
    /// Trozos que ha habido que repetir porque no empezaban donde acababa el anterior.
    rehechos: usize,
    /// No sale ninguna pieza más.
    parado: bool,
    acabado: bool,
}

/// Lo que pasa de un trozo al siguiente en [`FlateParalelo::tanda`].
struct Cola<'a> {
    /// A qué trozo le toca.
    toca: usize,
    bit: u64,
    ventana: Vec<u8>,
    /// Lo que queda por repartir de la salida; nada desde que una pieza no cabe.
    libre: Option<&'a mut [u8]>,
    puestos: usize,
    /// En orden, las piezas que no han cabido.
    tardias: Vec<Vec<u8>>,
    /// Trozos que han valido.
    buenos: usize,
    parado: bool,
    acabado: bool,
    desmesurado: bool,
}

/// Como [`Aviso`], para [`Cola`].
struct AvisoCola<'a, 'b>(&'a Mutex<Cola<'b>>, &'a Condvar);

impl Drop for AvisoCola<'_, '_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).parado = true;
            self.1.notify_all();
        }
    }
}

/// Si un hilo entra en pánico, que los demás no lo esperen.
struct Aviso<'a>(&'a Mutex<Turno>, &'a Condvar);

impl Drop for Aviso<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).parado = true;
            self.1.notify_all();
        }
    }
}

/// Un stream Flate grande que se descomprime por tandas de trozos en paralelo.
pub struct FlateParalelo {
    leer: LeerEn,
    largo: u64,
    repartir: Repartir,
    hilos: usize,
    trozos: Vec<Mutex<Trozo>>,
    /// Por dónde va, en bits, y los últimos bytes que han salido.
    bit: u64,
    ventana: Vec<u8>,
    sal: Vec<u8>,
    pos: usize,
    acabado: bool,
    /// Tandas seguidas que no han compensado.
    malas: u32,
    /// Dónde empieza cada pieza de la última [`Self::tuberia`].
    previos: Vec<(u64, Vec<u8>)>,
    /// Si va a ir todo a un solo búfer.
    entero: bool,
    /// Bytes que entraron y que salieron en la última tanda.
    razon: Option<(u64, u64)>,
    serie: Option<Flate<Resto>>,
}

/// Lo que queda de la entrada, en secuencia.
struct Resto {
    leer: LeerEn,
    pos: u64,
    largo: u64,
}

impl Origen for Resto {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        let n = (self.largo - self.pos).min(buf.len() as u64) as usize;
        let n = if n == 0 { 0 } else { (self.leer)(self.pos, &mut buf[..n]) };
        self.pos += n as u64;
        Ok(n)
    }
}

impl FlateParalelo {
    /// `largo`: bytes comprimidos. Error si no son zlib.
    pub fn new(leer: LeerEn, largo: u64, repartir: Repartir, hilos: usize) -> Result<FlateParalelo, ErrorFiltro> {
        let mut c = [0; 2];
        leer(0, &mut c);
        Ok(FlateParalelo {
            bit: crate::flate::cabecera_zlib(&c)? as u64 * 8,
            leer,
            largo,
            repartir,
            hilos: hilos.max(1),
            trozos: vec![],
            ventana: vec![],
            sal: vec![],
            pos: 0,
            acabado: false,
            malas: 0,
            previos: vec![],
            entero: false,
            razon: None,
            serie: None,
        })
    }

    /// Avisa de que se va a leer todo seguido y a un solo búfer, para reservarlo de una vez.
    pub fn se_lee_entero(&mut self) {
        self.entero = true;
    }

    /// Si se puede llamar a [`Self::tuberia`].
    pub fn listo(&self) -> bool {
        self.pos == self.sal.len() && self.serie.is_none() && !self.acabado
    }

    /// Descomprime piezas seguidas y las pasa a `f` según salen, cada una en el hilo que la ha descomprimido y con sus
    /// bytes aún en la caché: su orden y un búfer con `cabeza` bytes libres delante. Los que comparten el resultado
    /// se esperan unos a otros solo para pasarse la ventana. Cuando `f` da `false` no se empiezan más piezas. Da
    /// cuántas ha habido: puede no ser ninguna, y entonces hay que leer de la otra manera.
    pub fn tuberia(&mut self, cabeza: usize, f: &(dyn Fn(usize, &mut [u8]) -> bool + Sync)) -> usize {
        self.previos.clear();
        if !self.listo() {
            return 0;
        }
        let base = self.bit / 8;
        let quedan = self.largo.saturating_sub(base) as usize;
        let por = (quedan / (4 * self.hilos)).clamp(TROZO_MINIMO, PIEZA);
        let n = quedan.div_ceil(por).max(1);
        while self.trozos.len() < self.hilos {
            self.trozos.push(Mutex::new(Trozo::new()));
        }
        let turno = Mutex::new(Turno {
            toca: 0,
            bit: self.bit,
            ventana: self.ventana.clone(),
            previos: vec![],
            rehechos: 0,
            parado: false,
            acabado: false,
        });
        let hay = Condvar::new();
        let (siguiente, basta) = (AtomicUsize::new(0), AtomicBool::new(false));
        let (leer, largo, bit, ventana, trozos) = (&self.leer, self.largo, self.bit, &self.ventana, &self.trozos);
        (self.repartir)(self.hilos, &|h| {
            let Ok(mut t) = trozos[h].lock() else { return };
            let _aviso = Aviso(&turno, &hay);
            let mut tabla = tabla_vacia();
            // Quien toma una pieza la acaba: las siguientes la esperan.
            while !basta.load(Ordering::Relaxed) {
                let k = siguiente.fetch_add(1, Ordering::Relaxed);
                if k >= n {
                    break;
                }
                let ini = base + (k * por) as u64;
                let fin = (ini + por as u64).min(largo);
                if k == 0 {
                    t.decodificar(leer, bit, fin, largo, Some(ventana));
                } else {
                    t.decodificar(leer, ini * 8, fin, largo, None);
                }
                let Ok(mut c) = turno.lock() else { return };
                while c.toca != k && !c.parado {
                    let Ok(d) = hay.wait(c) else { return };
                    c = d;
                }
                if c.parado {
                    break;
                }
                c.toca += 1;
                if k > 0 && (t.como == Como::Nada || t.ini != c.bit) {
                    if c.bit >= fin * 8 {
                        // Un bloque más largo que un trozo se salta los que caen dentro.
                        hay.notify_all();
                        continue;
                    }
                    c.rehechos += 1;
                    if c.rehechos > 4 && c.rehechos * 4 > k {
                        // No se reconocen los bloques: no compensa.
                        c.parado = true;
                        hay.notify_all();
                        break;
                    }
                    t.decodificar(leer, c.bit, fin, largo, Some(&c.ventana));
                }
                if matches!(t.como, Como::Nada | Como::Desmesurado) {
                    c.parado = true;
                    hay.notify_all();
                    break;
                }
                let orden = c.previos.len();
                let v = std::mem::take(&mut c.ventana);
                poner(&mut tabla, &v);
                t.ventana(&tabla, &mut c.ventana);
                let antes = c.bit;
                c.previos.push((antes, v));
                c.bit = t.fin;
                if t.como == Como::Fin {
                    (c.acabado, c.parado) = (true, true);
                }
                drop(c);
                hay.notify_all();
                let largo = cabeza + t.salida();
                let mut sal = std::mem::take(&mut t.sal);
                alargar(&mut sal, 0, largo);
                t.completar(&tabla, &mut sal[cabeza..largo]);
                if !f(orden, &mut sal[..largo]) {
                    basta.store(true, Ordering::Relaxed);
                }
                t.sal = sal;
            }
        });
        let c = turno.into_inner().unwrap_or_else(|e| e.into_inner());
        (self.bit, self.ventana, self.previos, self.acabado) = (c.bit, c.ventana, c.previos, c.acabado);
        self.previos.len()
    }

    /// Vuelve al principio de una pieza de la última [`Self::tuberia`].
    pub fn volver(&mut self, pieza: usize) {
        if let Some((bit, ventana)) = self.previos.get_mut(pieza) {
            (self.bit, self.ventana, self.acabado) = (*bit, std::mem::take(ventana), false);
            self.previos.clear();
        }
    }

    /// Descomprime otra tanda en `sal` a partir de `desde`, y da cuántos bytes ha puesto.
    ///
    /// Cada hilo usa un solo [`Trozo`] para todas las piezas que le tocan: las decodifica, espera su turno para recibir
    /// la ventana y las completa en su sitio. Así solo hay tantos trozos en memoria como hilos.
    fn tanda(&mut self, sal: &mut Vec<u8>, desde: usize) -> usize {
        let base = self.bit / 8;
        let quedan = self.largo.saturating_sub(base) as usize;
        let por = (quedan / (2 * self.hilos)).clamp(TROZO_MINIMO, TROZO);
        let n = quedan.div_ceil(por).clamp(1, 3 * self.hilos);
        let hilos = self.hilos.min(n);
        while self.trozos.len() < hilos {
            self.trozos.push(Mutex::new(Trozo::new()));
        }
        // Sitio para lo que se espera que salga, con holgura: lo que no se escribe no ocupa memoria. Lo que aun así
        // no quepa va aparte y se añade al final.
        let entrada = (n * por).min(quedan);
        let sitio = match self.razon {
            Some((e, s)) => (entrada as u128 * s as u128 / e.max(1) as u128 * 5 / 4) as usize + SITIO_DE_MAS,
            None => entrada.saturating_mul(4).saturating_add(SITIO_DE_MAS),
        };
        let mut largo = desde.saturating_add(sitio.min(TOPE_SITIO));
        if self.entero && sal.capacity() < largo {
            // Y para lo que faltará después, si lo demás se comprime como lo que se lleva visto.
            let (e, s) = self.razon.unwrap_or((1, 4));
            let faltara = (quedan - entrada) as u128 * s as u128 / e.max(1) as u128;
            largo += faltara.min(MARGEN_ENTERO) as usize;
        }
        alargar(sal, desde, largo);
        let cola = Mutex::new(Cola {
            toca: 0,
            bit: self.bit,
            ventana: std::mem::take(&mut self.ventana),
            libre: Some(&mut sal[desde..]),
            puestos: 0,
            tardias: vec![],
            buenos: 0,
            parado: false,
            acabado: false,
            desmesurado: false,
        });
        let hay = Condvar::new();
        let siguiente = AtomicUsize::new(0);
        let (leer, largo, bit, trozos) = (&self.leer, self.largo, self.bit, &self.trozos);
        let ventana = cola.lock().map(|c| c.ventana.clone()).unwrap_or_default();
        (self.repartir)(hilos, &|h| {
            let Ok(mut t) = trozos[h].lock() else { return };
            let _aviso = AvisoCola(&cola, &hay);
            let mut tabla = tabla_vacia();
            loop {
                // Quien toma una pieza la acaba: las siguientes la esperan.
                let i = siguiente.fetch_add(1, Ordering::Relaxed);
                if i >= n || cola.lock().map_or(true, |c| c.parado) {
                    break;
                }
                let ini = base + (i * por) as u64;
                let fin = (ini + por as u64).min(largo);
                if i == 0 {
                    t.decodificar(leer, bit, fin, largo, Some(&ventana));
                } else {
                    t.decodificar(leer, ini * 8, fin, largo, None);
                }
                let Ok(mut c) = cola.lock() else { return };
                while c.toca != i && !c.parado {
                    let Ok(d) = hay.wait(c) else { return };
                    c = d;
                }
                if c.parado {
                    break;
                }
                c.toca += 1;
                if i > 0 && (t.como == Como::Nada || t.ini != c.bit) {
                    // Un bloque más largo que un trozo se salta los que caen dentro.
                    drop(c);
                    hay.notify_all();
                    continue;
                }
                if t.como == Como::Desmesurado {
                    c.desmesurado = i == 0;
                    c.parado = true;
                    drop(c);
                    hay.notify_all();
                    break;
                }
                // Con marcas hace falta la ventana de antes; la siguiente se saca ya, para que espere lo menos posible.
                if t.nm > 0 {
                    poner(&mut tabla, &c.ventana);
                }
                t.ventana(&tabla, &mut c.ventana);
                c.bit = t.fin;
                c.buenos += 1;
                if t.como == Como::Fin {
                    (c.acabado, c.parado) = (true, true);
                }
                let salen = t.salida();
                let sitio = match c.libre.take() {
                    Some(l) if l.len() >= salen => {
                        let (a, r) = l.split_at_mut(salen);
                        c.libre = Some(r);
                        c.puestos += salen;
                        Ok(a)
                    }
                    // Desde la primera que no cabe, todas aparte: van seguidas.
                    _ => {
                        c.tardias.push(vec![]);
                        Err(c.tardias.len() - 1)
                    }
                };
                drop(c);
                hay.notify_all();
                match sitio {
                    Ok(s) => t.completar(&tabla, s),
                    Err(k) => {
                        let mut v = vec![0; salen];
                        t.completar(&tabla, &mut v);
                        if let Ok(mut c) = cola.lock() {
                            c.tardias[k] = v;
                        }
                    }
                }
            }
        });
        let c = cola.into_inner().unwrap_or_else(|e| e.into_inner());
        let (puestos, tardias) = (c.puestos, c.tardias);
        (self.bit, self.ventana, self.acabado) = (c.bit, c.ventana, c.acabado);
        let (buenos, desmesurado) = (c.buenos, c.desmesurado);
        let total = puestos + tardias.iter().map(Vec::len).sum::<usize>();
        if !tardias.is_empty() {
            alargar(sal, desde + puestos, desde + total);
            let mut p = desde + puestos;
            for v in &tardias {
                sal[p..p + v.len()].copy_from_slice(v);
                p += v.len();
            }
        }
        let usados = self.bit / 8 - base;
        if usados > 0 {
            self.razon = Some((usados, total as u64));
        }
        let mala = n > 4 && buenos * 4 < n && !self.acabado;
        self.malas = if mala { self.malas + 1 } else { 0 };
        if desmesurado || self.malas > 2 {
            let resto = Resto { leer: self.leer.clone(), pos: self.bit / 8, largo: self.largo };
            self.serie = Some(Flate::desde(resto, (self.bit % 8) as usize, &self.ventana));
            self.trozos = vec![];
        }
        total
    }
}

impl Origen for FlateParalelo {
    fn leer(&mut self, buf: &mut [u8]) -> Result<usize, ErrorFiltro> {
        while self.pos == self.sal.len() {
            if let Some(s) = &mut self.serie {
                return s.leer(buf);
            }
            if self.acabado || buf.is_empty() {
                return Ok(0);
            }
            let mut sal = std::mem::take(&mut self.sal);
            let n = self.tanda(&mut sal, 0);
            sal.truncate(n);
            (self.sal, self.pos) = (sal, 0);
        }
        let r = &self.sal[self.pos..];
        let n = r.len().min(buf.len());
        buf[..n].copy_from_slice(&r[..n]);
        self.pos += n;
        Ok(n)
    }

    fn reparte(&self) -> bool {
        self.serie.is_none() && !self.acabado
    }

    fn en_paralelo(&mut self) -> Option<&mut FlateParalelo> {
        self.listo().then_some(self)
    }

    /// Una tanda entera, directamente en `buf`.
    fn anexar(&mut self, buf: &mut Vec<u8>, n: usize, quiere: usize) -> Result<usize, ErrorFiltro> {
        while self.pos == self.sal.len() && self.serie.is_none() && !self.acabado {
            let k = self.tanda(buf, n);
            if k > 0 {
                return Ok(k);
            }
        }
        // Lo que quedara de una tanda anterior, o lo que se lea en secuencia.
        let mut k = 0;
        alargar(buf, n, n + quiere);
        while k < quiere {
            match self.leer(&mut buf[n + k..n + quiere]) {
                Ok(0) => break,
                Ok(l) => k += l,
                Err(_) if k > 0 => break,
                Err(e) => return Err(e),
            }
            if self.pos == self.sal.len() && self.serie.is_none() {
                break;
            }
        }
        Ok(k)
    }
}

const _: () = assert!(RESGUARDO >= 8 && MARGEN > 258 + 16);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::leer_todo;

    fn abrir(d: Vec<u8>) -> FlateParalelo {
        let largo = d.len() as u64;
        let leer: LeerEn = Arc::new(move |p, b| {
            let r = &d[(p as usize).min(d.len())..];
            let n = r.len().min(b.len());
            b[..n].copy_from_slice(&r[..n]);
            n
        });
        let repartir: Repartir = Arc::new(|n, f| {
            std::thread::scope(|s| {
                (0..n).for_each(|i| _ = s.spawn(move || f(i)));
            });
        });
        FlateParalelo::new(leer, largo, repartir, 4).expect("zlib")
    }

    fn paralelo(d: Vec<u8>) -> Vec<u8> {
        leer_todo(&mut abrir(d), usize::MAX).expect("paralelo")
    }

    /// Lo que da la tubería, dejándolo y volviendo atrás en la pieza `para` de cada vuelta, y al final en secuencia.
    /// También cuántas piezas han valido.
    fn por_tuberia(d: Vec<u8>, para: usize, vueltas: usize) -> (Vec<u8>, usize) {
        const CABEZA: usize = 100;
        let mut f = abrir(d);
        let (mut sal, mut valen) = (vec![], 0);
        for _ in 0..vueltas {
            let hechas = Mutex::new(std::collections::BTreeMap::new());
            let n = f.tuberia(CABEZA, &|k, v| {
                v[..CABEZA].fill(b'#');
                hechas.lock().expect("hechas").insert(k, v[CABEZA..].to_vec());
                k < para
            });
            let hechas = hechas.into_inner().expect("hechas");
            assert!(hechas.keys().copied().eq(0..n));
            hechas.into_values().take(para).for_each(|v| sal.extend(v));
            valen += n.min(para);
            if n > para {
                f.volver(para);
            }
        }
        sal.extend(leer_todo(&mut f, usize::MAX).expect("resto"));
        (sal, valen)
    }

    fn texto(n: usize) -> Vec<u8> {
        let mut x = 1u32;
        let mut v = Vec::new();
        while v.len() < n {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            v.extend(format!("{} {} l ", x >> 20, x >> 28).into_bytes());
        }
        v
    }

    #[test]
    fn igual_que_en_secuencia() {
        let t = texto(12 << 20);
        let c = miniz_oxide::deflate::compress_to_vec_zlib(&t, 6);
        assert!(paralelo(c.clone()) == t);
        // Cortado, lo mismo que en secuencia.
        let c = c[..c.len() * 2 / 3].to_vec();
        let s = leer_todo(&mut Flate::new(crate::EnMemoria::new(&c)), usize::MAX).expect("serie");
        assert!(s.len() > 6 << 20 && t.starts_with(&s));
        assert!(paralelo(c) == s);
    }

    /// Si la salida se dispara a mitad, las piezas que no caben en lo reservado van aparte y en su orden.
    #[test]
    fn tanda_que_sale_mucho_mayor_de_lo_esperado() {
        let mut x = 1u32;
        let mut azar = || {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            x >> 16
        };
        // Se comprime a la mitad, y luego unas treinta veces.
        let mut t: Vec<u8> = (0..10 << 20).map(|_| b'a' + (azar() & 15) as u8).collect();
        while t.len() < 90 << 20 {
            let i = t.len() - 100 - azar() as usize % 30_000;
            let trozo = t[i..i + 96].to_vec();
            t.extend(trozo);
        }
        let c = miniz_oxide::deflate::compress_to_vec_zlib(&t, 6);
        assert!(c.len() > 5 << 20 && c.len() < 12 << 20, "{}", c.len());
        assert!(paralelo(c.clone()) == t);
        // La primera tanda ya con lo que salió de otra que no se parece.
        let mut f = abrir(c);
        f.razon = Some((1000, 1));
        let mut v = Vec::new();
        let n = f.tanda(&mut v, 0);
        assert!(n > SITIO_DE_MAS * 2 && v[..n] == t[..n]);
    }

    #[test]
    fn tuberia_igual_que_en_secuencia() {
        let t = texto(12 << 20);
        let c = miniz_oxide::deflate::compress_to_vec_zlib(&t, 6);
        for (para, vueltas) in [(usize::MAX, 1), (0, 1), (3, 1), (2, 4)] {
            let (sal, valen) = por_tuberia(c.clone(), para, vueltas);
            assert!(sal == t, "para en {para}");
            assert!(valen >= para.min(8).min(vueltas * para.min(8)), "para en {para}: {valen}");
        }
        // Cortado, hasta donde llegue la secuencia.
        let c = c[..c.len() * 2 / 3].to_vec();
        let s = leer_todo(&mut Flate::new(crate::EnMemoria::new(&c)), usize::MAX).expect("serie");
        assert!(por_tuberia(c, usize::MAX, 1).0 == s);
    }

    #[test]
    fn sin_bloques_que_reconocer() {
        // Bloques fijos (nivel 1 de miniz), crudos (nivel 0) y una bomba: se sigue en secuencia.
        let mut azar = texto(3 << 20);
        let mut x = 9u32;
        azar.iter_mut().for_each(|b| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            *b = (x >> 24) as u8;
        });
        for (t, nivel) in [(azar, 0), (vec![7; 300 << 20], 6), (texto(4 << 20), 1)] {
            let c = miniz_oxide::deflate::compress_to_vec_zlib(&t, nivel);
            assert!(paralelo(c.clone()) == t, "nivel {nivel}");
            assert!(por_tuberia(c, usize::MAX, 1).0 == t, "nivel {nivel}, tubería");
        }
    }

    #[test]
    fn buscar_como_mirando_uno_a_uno() {
        // Bits al azar y, de vez en cuando, cabeceras de verdad y ristras de unos.
        let mut x = 5u64;
        let mut e: Vec<u8> = (0..60_000)
            .map(|_| {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
                (x >> 40) as u8
            })
            .collect();
        (0..60_000).step_by(997).for_each(|i| e[i..i + 3].fill(0xff));
        // La cuenta de siempre, longitud a longitud.
        let lento = |b: usize| {
            let bit = |i: usize| e.get(i / 8).map_or(0, |&x| (x >> (i % 8) & 1) as usize);
            let n = |i: usize, k: usize| (0..k).map(|j| bit(b + i + j) << j).sum::<usize>();
            let llena = (0..n(13, 4) + 4).map(|i| (128 >> n(17 + 3 * i, 3)) & 127).sum::<usize>();
            n(0, 3) == 4 && n(3, 5) < 30 && n(8, 5) < 30 && llena == 128
        };
        let total = e.len() * 8;
        let (mut b, mut hay) = (3, 0);
        while let Some(i) = buscar(&e, b, total) {
            assert!((b..i).all(|k| !lento(k)) && lento(i));
            (b, hay) = (i + 1, hay + 1);
        }
        assert!((b..total).all(|k| !lento(k)) && hay > 100);
        assert_eq!(buscar(&e, 3, 4), None);
    }
}
