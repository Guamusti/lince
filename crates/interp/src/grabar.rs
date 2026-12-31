//! Graba la lista de dibujo, con un tope de memoria: cuando se llena, se pinta y se sigue.

use std::sync::{Arc, Mutex};

use raster::{Caja, Capa, Geo, Indice, Lista, Obra, Op, Punto, Px, Regla, Reparto, Talleres, Trayecto, pintar_en_bytes, pintar_en_factores, pintar_listas};
use sintaxis::{Error, Resultado};

/// Bytes de lista a partir de los que se pinta lo grabado.
pub const TOPE_LISTA: usize = 96 << 20;

/// Una lista terminada y qué toca cada banda.
pub type Cerrada = Arc<(Lista, Indice)>;

/// Dónde se pinta: la página, un grupo o una celda.
pub struct Destino {
    pub lista: Lista,
    /// Listas ya cerradas, que van antes. Fuera de una página entera, solo mientras se pinta.
    previas: Vec<Cerrada>,
    peso_previas: usize,
    /// Listas vacías, para reaprovechar su memoria.
    pub libres: Vec<Lista>,
    /// Memoria de trabajo de los hilos. La de una página sirve para las siguientes.
    talleres: Arc<Talleres>,
    /// Píxeles que ocupa: x0, y0, ancho, alto.
    pub marco: (usize, usize, usize, usize),
    /// Puntos ya volcados en listas cerradas (para acotar trabajo en explosiones de Forms anidados).
    pts_cerrados: usize,
    /// Donde se pinta lo que ya no cabe en listas. Empieza con el primer volcado, o con una tubería.
    obra: Option<Obra>,
    tope: usize,
    /// La celda de un patrón no se puede volcar: no se sabe dónde caerá.
    pub celda: bool,
    /// Un trozo de la página que se interpreta aparte: tampoco se vuelca.
    trozo: bool,
}

/// Lo que puede pesar la lista de un trozo de página.
const TOPE_TROZO: usize = 64 << 20;

fn sin_memoria() -> Error {
    Error::new("sin memoria para el lienzo")
}

impl Destino {
    pub fn new(marco: (usize, usize, usize, usize)) -> Self {
        Self {
            lista: Lista::default(),
            previas: Vec::new(),
            peso_previas: 0,
            libres: Vec::new(),
            talleres: Arc::default(),
            marco,
            pts_cerrados: 0,
            obra: None,
            tope: TOPE_LISTA,
            celda: false,
            trozo: false,
        }
    }

    /// Para la página entera, con los talleres de las anteriores.
    pub fn pagina(ancho: usize, alto: usize, talleres: Arc<Talleres>) -> Self {
        Self { libres: talleres.listas(), talleres, ..Self::new((0, 0, ancho, alto)) }
    }

    /// Para algo que se pinta aparte, con la memoria de trabajo de este.
    pub fn otro(&self, marco: (usize, usize, usize, usize)) -> Self {
        Self { talleres: self.talleres.clone(), ..Self::new(marco) }
    }

    /// Para un trozo de la página, que graba en `lista`.
    pub fn trozo(marco: (usize, usize, usize, usize), lista: Lista) -> Self {
        Self { lista, trozo: true, tope: TOPE_TROZO, ..Self::new(marco) }
    }

    /// Cierra la lista en curso y la pone con las ya cerradas.
    fn cerrar(&mut self) {
        if !self.lista.is_empty() {
            self.pts_cerrados = self.pts_cerrados.saturating_add(self.lista.pts.len());
            let i = Indice::new(&self.lista, self.marco.1, self.marco.3);
            let nueva = Lista { fija: self.lista.fija, funde: self.lista.funde, golpe: self.lista.golpe, ..self.libres.pop().unwrap_or_default() };
            let l = std::mem::replace(&mut self.lista, nueva);
            self.poner(Arc::new((l, i)));
        }
    }

    /// Puntos totales acumulados en este destino (lista abierta + listas ya cerradas).
    pub fn pts_totales(&self) -> usize {
        self.pts_cerrados.saturating_add(self.lista.pts.len())
    }

    fn poner(&mut self, l: Cerrada) {
        self.peso_previas += l.0.peso() + l.1.peso();
        self.lista.funde |= l.0.funde;
        self.previas.push(l);
    }

    /// Si ya hay algo pintado.
    pub fn pintado(&self) -> bool {
        self.obra.is_some()
    }

    pub fn previas_len(&self) -> usize {
        self.previas.len()
    }

    /// Pasa lo grabado a la obra, y la presta. Si no la hay, empieza una, que con `espera` no pinta hasta que sea seguro
    /// que [`Destino::bytes`] no miraría las costuras. `None` si no hay memoria.
    pub fn prestar(&mut self, espera: bool) -> Option<Obra> {
        let o = self.obra.take().or_else(|| Obra::new(self.marco, self.talleres.clone(), espera))?;
        self.cerrar();
        self.peso_previas = 0;
        self.previas.drain(..).for_each(|l| o.poner(l));
        Some(o)
    }

    /// Recoge la obra prestada; si no ha llegado a pintar nada, se queda solo con sus listas. `funde`: si hay modos de
    /// fusión en lo que se le ha añadido.
    pub fn devolver(&mut self, mut o: Obra, funde: bool) {
        self.lista.funde |= funde;
        match o.intacta() {
            Some(l) => l.into_iter().for_each(|l| self.poner(l)),
            None => self.obra = Some(o),
        }
    }

    /// Añade una lista hecha aparte, ya mirada, y pinta si se junta demasiado.
    pub fn anexar(&mut self, l: Lista, i: Indice, reparto: Reparto) -> Resultado<()> {
        if l.is_empty() {
            if l.reservado() > 0 {
                self.libres.push(l);
            }
            return Ok(());
        }
        self.compartir(Arc::new((l, i)), reparto)
    }

    /// Añade una lista que puede estar en más sitios.
    pub fn compartir(&mut self, l: Cerrada, reparto: Reparto) -> Resultado<()> {
        self.cerrar();
        self.poner(l);
        if self.peso_previas < self.tope { Ok(()) } else { self.volcar(reparto) }
    }

    /// Añade una operación; si la lista pesa demasiado, la pinta.
    #[inline]
    pub fn op(&mut self, op: Op, reparto: Reparto) -> Resultado<()> {
        self.lista.ops.push(op);
        if self.lista.ops.len().is_multiple_of(256) || self.lista.pts.len() * 32 > self.tope || self.lista.anidado > 4 * self.tope {
            self.revisar(reparto)?;
        }
        Ok(())
    }

    /// Mira de vez en cuando si la lista pesa demasiado, después de añadir una operación por otro camino.
    #[inline]
    pub fn quiza(&mut self, reparto: Reparto) -> Resultado<()> {
        if self.lista.motas.len().is_multiple_of(256) { self.revisar(reparto) } else { Ok(()) }
    }

    #[cold]
    pub fn revisar(&mut self, reparto: Reparto) -> Resultado<()> {
        if self.lista.peso() + self.peso_previas < self.tope {
            return Ok(());
        }
        if self.celda {
            return Err(Error::new("la celda de un patrón pesa demasiado"));
        }
        if self.trozo {
            return Err(Error::new("el trozo de página pesa demasiado"));
        }
        self.volcar(reparto)
    }

    /// Pinta lo grabado y deja la lista vacía. Los recortes siguen puestos en la obra.
    pub fn volcar(&mut self, reparto: Reparto) -> Resultado<()> {
        let mut o = self.prestar(false).ok_or_else(sin_memoria)?;
        let libres = Mutex::new(std::mem::take(&mut self.libres));
        o.apurar(reparto, &|l| {
            if let Ok(mut v) = libres.lock() {
                v.push(l);
            }
        });
        self.libres = libres.into_inner().unwrap_or_default();
        self.obra = Some(o);
        Ok(())
    }

    /// Termina y da la capa pintada.
    pub fn capa_final(mut self, reparto: Reparto) -> Resultado<Capa> {
        if self.pintado() {
            return self.prestar(false).and_then(|o| o.capa(reparto)).ok_or_else(sin_memoria);
        }
        let (x, y, w, h) = self.marco;
        let mut c = Capa::new(x, y, w, h).ok_or_else(sin_memoria)?;
        self.cerrar();
        pintar_listas(&mut c, &self.previas, &self.talleres, reparto);
        Ok(c)
    }

    /// Termina y da lo grabado y, si no ha cabido, lo pintado: entonces la lista está vacía.
    pub fn para_grupo(mut self, reparto: Reparto) -> Resultado<(Lista, Option<Capa>)> {
        if !self.pintado() {
            return Ok((self.lista, None));
        }
        let vacia = Lista { fija: self.lista.fija, funde: self.lista.funde, golpe: self.lista.golpe, ..Lista::default() };
        self.lista.funde = false;
        Ok((vacia, Some(self.capa_final(reparto)?)))
    }

    /// Caja que cubren las pinturas grabadas, si aún están todas en `lista`. `None` si ya hay listas previas o una obra.
    pub fn caja_pintas(&self) -> Option<Option<Caja>> {
        if self.pintado() || !self.previas.is_empty() {
            return None;
        }
        let mut c = Caja::VACIA;
        for op in &self.lista.ops {
            match op {
                Op::Guardar | Op::Restaurar | Op::Recortar(_) => {}
                Op::Pintar(g, _) => c = c.unir(&g.caja),
                Op::Glifos(_, _, caja, _) => c = c.unir(caja),
                Op::Patron(p) => c = c.unir(&p.geo.caja),
                Op::Grupo(g) => c = c.unir(&Caja::new(g.x0 as f64, g.y0 as f64, g.x1 as f64, g.y1 as f64)),
                Op::Motas(i, f, _) => {
                    for m in &self.lista.motas[*i as usize..*f as usize] {
                        c = c.unir(&Caja::new(m.x as f64, m.y as f64, m.x as f64 + 1.0, m.y as f64 + 1.0));
                    }
                }
                Op::Discos(i, f, r, _) => {
                    let r = *r as f64;
                    for p in &self.lista.discos[*i as usize..*f as usize] {
                        c = c.unir(&Caja::new(p[0] as f64 - r, p[1] as f64 - r, p[0] as f64 + r, p[1] as f64 + r));
                    }
                }
            }
        }
        Some((!c.es_vacia()).then_some(c))
    }

    /// Termina y da lo que diga `valor` de cada píxel.
    pub fn factores(mut self, reparto: Reparto, valor: impl Fn(&Px) -> f32 + Sync) -> Resultado<Vec<f32>> {
        if self.pintado() {
            return Ok(self.capa_final(reparto)?.px.iter().map(valor).collect());
        }
        self.cerrar();
        pintar_en_factores(self.marco, &self.previas, &self.talleres, reparto, valor).ok_or_else(sin_memoria)
    }

    /// Termina y da la página en bytes sobre blanco: RGB (`N` = 3) o RGBA (`N` = 4). `sin_costuras`: que los
    /// polígonos que comparten un lado no dejen ver el fondo por él.
    pub fn bytes<const N: usize>(mut self, reparto: Reparto, sin_costuras: bool) -> Resultado<Vec<u8>> {
        if self.pintado() {
            let o = self.prestar(false).ok_or_else(sin_memoria)?;
            let libres = Mutex::new(self.libres);
            let v = o.bytes::<N>(reparto, &|l| {
                if let Ok(mut v) = libres.lock() {
                    v.push(l);
                }
            });
            self.talleres.guardar(libres.into_inner().unwrap_or_default().into_iter().chain([self.lista]));
            return v.ok_or_else(sin_memoria);
        }
        self.cerrar();
        let v = pintar_en_bytes::<N>(self.marco, &self.previas, &self.talleres, reparto, sin_costuras);
        let usadas = self.previas.into_iter().filter_map(Arc::into_inner).map(|l| l.0);
        self.talleres.guardar(usadas.chain(self.libres).chain([self.lista]));
        v.ok_or_else(sin_memoria)
    }
}

/// Graba un recorte y devuelve su geometría. Si el path no tiene área, recorta todo y devuelve `None`.
pub fn grabar_recorte(l: &mut Lista, t: &Trayecto, regla: Regla) -> Option<Geo> {
    // Si un recorte trae miles de subpaths pequeños repetidos (p. ej. 300.000 rectángulos idénticos),
    // deduplicarlos antes de grabar conserva exactamente el mismo recorte (y la paridad en ParImpar).
    if t.subs.len() >= 1024 {
        let mut t2 = Trayecto::new();
        let mut cambio = false;
        match regla {
            Regla::NoNulo => {
                let mut vistos: std::collections::HashSet<Vec<[u64; 2]>> = std::collections::HashSet::new();
                for &(i, f, _) in &t.subs {
                    let pts = &t.puntos[i..f];
                    if pts.len() < 3 {
                        continue;
                    }
                    if pts.len() <= 8 {
                        let clave: Vec<[u64; 2]> = pts.iter().map(|p| [p.x.to_bits(), p.y.to_bits()]).collect();
                        if !vistos.insert(clave) {
                            cambio = true;
                            continue;
                        }
                    }
                    t2.poligono(pts.iter().copied());
                }
            }
            Regla::ParImpar => {
                let mut paridad: std::collections::HashMap<Vec<[u64; 2]>, (usize, bool)> =
                    std::collections::HashMap::new();
                let mut grandes = Vec::new();
                for (k, &(i, f, _)) in t.subs.iter().enumerate() {
                    let pts = &t.puntos[i..f];
                    if pts.len() < 3 {
                        continue;
                    }
                    if pts.len() <= 8 {
                        let clave: Vec<[u64; 2]> = pts.iter().map(|p| [p.x.to_bits(), p.y.to_bits()]).collect();
                        paridad
                            .entry(clave)
                            .and_modify(|e| {
                                e.1 = !e.1;
                                cambio = true;
                            })
                            .or_insert((k, true));
                    } else {
                        grandes.push(k);
                    }
                }
                if cambio {
                    for (k, impar) in paridad.into_values() {
                        if impar {
                            let (i, f, _) = t.subs[k];
                            t2.poligono(t.puntos[i..f].iter().copied());
                        }
                    }
                    for k in grandes {
                        let (i, f, _) = t.subs[k];
                        t2.poligono(t.puntos[i..f].iter().copied());
                    }
                }
            }
        }
        if cambio {
            return if let Some(g) = l.geo(&t2, regla) {
                l.ops.push(Op::Recortar(g));
                Some(g)
            } else {
                let mut vacio = Trayecto::new();
                vacio.rectangulo(&Caja::new(-1.0, -1.0, -1.0, -1.0));
                if let Some(g) = l.geo(&vacio, Regla::NoNulo) {
                    l.ops.push(Op::Recortar(g));
                }
                None
            };
        }
    }
    if let Some(g) = l.geo(t, regla) {
        l.ops.push(Op::Recortar(g));
        return Some(g);
    }
    let mut nada = Trayecto::new();
    nada.poligono([Punto::default(); 4]);
    if let Some(g) = l.geo(&nada, regla) {
        l.ops.push(Op::Recortar(g));
    }
    None
}
