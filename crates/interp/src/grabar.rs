//! Graba la lista de dibujo, con un tope de memoria: cuando se llena, se pinta y se sigue.

use raster::{Capa, Geo, Lista, Op, Punto, Regla, Reparto, Trayecto, pintar_en_bytes, pintar_lista};
use sintaxis::{Error, Resultado};

/// Bytes de lista a partir de los que se pinta lo grabado.
const TOPE_LISTA: usize = 96 << 20;

/// Dónde se pinta: la página, un grupo o una celda.
pub struct Destino {
    pub lista: Lista,
    /// Píxeles que ocupa: x0, y0, ancho, alto.
    pub marco: (usize, usize, usize, usize),
    /// Lo ya pintado. Se reserva al primer volcado.
    pub capa: Option<Capa>,
    tope: usize,
    /// La celda de un patrón no se puede volcar: no se sabe dónde caerá.
    pub celda: bool,
}

fn sin_memoria() -> Error {
    Error::new("sin memoria para el lienzo")
}

impl Destino {
    pub fn new(marco: (usize, usize, usize, usize)) -> Self {
        Self { lista: Lista::default(), marco, capa: None, tope: TOPE_LISTA, celda: false }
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

    #[cold]
    pub fn revisar(&mut self, reparto: Reparto) -> Resultado<()> {
        if self.lista.peso() < self.tope {
            return Ok(());
        }
        if self.celda {
            return Err(Error::new("la celda de un patrón pesa demasiado"));
        }
        self.volcar(reparto)
    }

    /// Pinta lo grabado y deja la lista vacía, salvo los recortes vigentes, que se vuelven a poner.
    pub fn volcar(&mut self, reparto: Reparto) -> Resultado<()> {
        let mut vigentes: Vec<Option<Geo>> = Vec::new(); // None es un Guardar
        for op in &self.lista.ops {
            match op {
                Op::Guardar => vigentes.push(None),
                Op::Restaurar => while let Some(Some(_)) = vigentes.pop() {},
                Op::Recortar(g) => vigentes.push(Some(*g)),
                _ => {}
            }
        }
        // Muchos recortes encadenados: volcar no liberaría casi nada. Se amplía el tope.
        let peso: usize =
            vigentes.iter().flatten().map(|g| 120 + 16 * self.lista.subs(g).map(<[Punto]>::len).sum::<usize>()).sum();
        if peso > self.tope / 4 && self.tope < 4 << 30 {
            self.tope *= 2;
            return Ok(());
        }
        let (x, y, w, h) = self.marco;
        if self.capa.is_none() {
            self.capa = Some(Capa::new(x, y, w, h).ok_or_else(sin_memoria)?);
        }
        self.lista.mirar(reparto);
        if let Some(c) = &mut self.capa {
            pintar_lista(c, &self.lista, reparto);
        }
        let mut nueva = Lista { fija: self.lista.fija, funde: self.lista.funde, ..Lista::default() };
        let mut t = Trayecto::new();
        for v in &vigentes {
            match v {
                None => nueva.ops.push(Op::Guardar),
                Some(g) => {
                    t.vaciar();
                    for s in self.lista.subs(g) {
                        t.poligono(s.iter().copied());
                    }
                    grabar_recorte(&mut nueva, &t, g.regla);
                }
            }
        }
        // Se reaprovecha la memoria de la lista.
        self.lista.vaciar();
        self.lista.ops.append(&mut nueva.ops);
        self.lista.pts.append(&mut nueva.pts);
        self.lista.fines.append(&mut nueva.fines);
        self.lista.dudosos.append(&mut nueva.dudosos);
        Ok(())
    }

    /// Termina y da la capa pintada.
    pub fn capa_final(mut self, reparto: Reparto) -> Resultado<Capa> {
        let (x, y, w, h) = self.marco;
        let mut c = match self.capa.take() {
            Some(c) => c,
            None => Capa::new(x, y, w, h).ok_or_else(sin_memoria)?,
        };
        self.lista.mirar(reparto);
        pintar_lista(&mut c, &self.lista, reparto);
        Ok(c)
    }

    /// Termina y da la página en bytes sobre blanco: RGB (`N` = 3) o RGBA (`N` = 4).
    pub fn bytes<const N: usize>(mut self, reparto: Reparto) -> Resultado<Vec<u8>> {
        self.lista.mirar(reparto);
        pintar_en_bytes::<N>(self.capa, self.marco, &self.lista, reparto).ok_or_else(sin_memoria)
    }
}

/// Graba un recorte y devuelve su geometría. Si el path no tiene área, recorta todo y devuelve `None`.
pub fn grabar_recorte(l: &mut Lista, t: &Trayecto, regla: Regla) -> Option<Geo> {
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
