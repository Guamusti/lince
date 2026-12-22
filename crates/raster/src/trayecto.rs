use crate::{Caja, Matriz, Punto};

/// Un path ya en coordenadas de dispositivo (píxeles), con las curvas aplanadas.
#[derive(Debug, Clone, Default)]
pub struct Trayecto {
    /// Todos los puntos, seguidos.
    pub puntos: Vec<Punto>,
    /// Subpaths: (inicio, fin) en `puntos`, y si se cerró con `h`.
    pub subs: Vec<(usize, usize, bool)>,
    abierto: Option<usize>,
    /// Marca los puntos interiores de las curvas aplanadas: ahí un trazo no lleva unión. Vacío si
    /// el path no tiene curvas (y si no, tan largo como `puntos` o más corto: lo que falta, `false`).
    suaves: Vec<bool>,
    /// Las vueltas de los subpaths marcados como simples; los demás, y los que falten, 0.
    vueltas: Vec<i8>,
}

/// Tolerancia de aplanado de curvas, en píxeles.
pub const TOLERANCIA: f64 = 0.02;
/// Segmentos máximos por curva: una curva enorme fuera de la página no puede costar millones.
const TOPE_SEGMENTOS: f64 = 4096.0;

impl Trayecto {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.puntos.is_empty()
    }

    pub fn vaciar(&mut self) {
        self.puntos.clear();
        self.suaves.clear();
        self.subs.clear();
        self.vueltas.clear();
        self.abierto = None;
    }

    fn cerrar_sub(&mut self, cerrado: bool) {
        if let Some(ini) = self.abierto.take() {
            self.subs.push((ini, self.puntos.len(), cerrado));
        }
    }

    pub fn mover(&mut self, p: Punto) {
        if let Some(ini) = self.abierto
            && self.puntos.len() - ini == 1
        {
            // Dos `m` seguidos: el primero no forma ningún subpath.
            self.puntos[ini] = p;
            return;
        }
        self.cerrar_sub(false);
        self.suaves.truncate(self.puntos.len());
        self.abierto = Some(self.puntos.len());
        self.puntos.push(p);
    }

    pub fn actual(&self) -> Option<Punto> {
        self.abierto.and(self.puntos.last().copied())
    }

    pub fn linea(&mut self, p: Punto) {
        if self.abierto.is_none() {
            // `l` sin punto actual: la especificación lo prohíbe; se toma como `m`.
            self.mover(p);
            return;
        }
        self.puntos.push(p);
    }

    /// Bézier cúbica desde el punto actual, aplanada con tolerancia en píxeles.
    pub fn curva(&mut self, p1: Punto, p2: Punto, p3: Punto) {
        let Some(p0) = self.actual() else {
            self.mover(p3);
            return;
        };
        // Fórmula de Wang: n segmentos bastan para un error ≤ TOLERANCIA.
        let (dx1, dy1) = (p0.x - 2.0 * p1.x + p2.x, p0.y - 2.0 * p1.y + p2.y);
        let (dx2, dy2) = (p1.x - 2.0 * p2.x + p3.x, p1.y - 2.0 * p2.y + p3.y);
        let m2 = (dx1 * dx1 + dy1 * dy1).max(dx2 * dx2 + dy2 * dy2);
        if 0.75 * 0.75 * m2 <= TOLERANCIA * TOLERANCIA {
            self.puntos.push(p3); // un solo segmento
            return;
        }
        let m = m2.sqrt();
        let n = (0.75 * m / TOLERANCIA).sqrt().ceil();
        let n = if n.is_finite() { n.clamp(1.0, TOPE_SEGMENTOS) as usize } else { 1 };
        self.puntos.reserve(n);
        if n > 1 {
            self.suaves.resize(self.puntos.len(), false);
            self.suaves.resize(self.puntos.len() + n - 1, true);
            let inv = 1.0 / n as f64;
            let ax = -p0.x + 3.0 * (p1.x - p2.x) + p3.x;
            let bx = 3.0 * (p0.x - 2.0 * p1.x + p2.x);
            let cx = 3.0 * (p1.x - p0.x);
            let ay = -p0.y + 3.0 * (p1.y - p2.y) + p3.y;
            let by = 3.0 * (p0.y - 2.0 * p1.y + p2.y);
            let cy = 3.0 * (p1.y - p0.y);
            for i in 1..n {
                let t = i as f64 * inv;
                self.puntos.push(Punto::new(
                    ((ax * t + bx) * t + cx) * t + p0.x,
                    ((ay * t + by) * t + cy) * t + p0.y,
                ));
            }
        }
        self.puntos.push(p3);
    }

    /// `h`: cierra el subpath actual. El punto actual vuelve al inicio del subpath.
    pub fn cerrar(&mut self) {
        if let Some(ini) = self.abierto {
            let p = self.puntos[ini];
            self.cerrar_sub(true);
            // Tras `h`, lo que siga sin `m` empieza en el inicio del subpath cerrado.
            self.abierto = Some(self.puntos.len());
            self.puntos.push(p);
        }
    }

    /// Termina el path para pintarlo.
    pub fn terminar(&mut self) {
        self.cerrar_sub(false);
    }

    /// Recorre los subpaths como listas de puntos.
    pub fn subtrayectos(&self) -> impl Iterator<Item = (&[Punto], bool)> {
        self.subs.iter().map(|&(i, f, c)| (&self.puntos[i..f], c))
    }

    /// Marca unos subpaths, que juntos tienen que ser un path simple con esas [`vueltas`](crate::vueltas_de) y no
    /// solaparse con ningún otro del path. Con 0 les quita la marca.
    pub fn marcar(&mut self, subs: std::ops::Range<usize>, vueltas: i8) {
        let subs = subs.start..subs.end.min(self.subs.len());
        if vueltas != 0 && self.vueltas.len() < subs.end {
            self.vueltas.resize(subs.end, 0);
        }
        let n = self.vueltas.len();
        self.vueltas[subs.start.min(n)..subs.end.min(n)].fill(vueltas);
    }

    pub(crate) fn vueltas(&self, sub: usize) -> i8 {
        self.vueltas.get(sub).copied().unwrap_or(0)
    }

    /// Si el punto `i` es interior de una curva aplanada.
    pub fn suave(&self, i: usize) -> bool {
        self.suaves.get(i).copied().unwrap_or(false)
    }

    /// Añade un polígono cerrado.
    pub fn poligono(&mut self, pts: impl IntoIterator<Item = Punto>) {
        self.cerrar_sub(false);
        let ini = self.puntos.len();
        self.puntos.extend(pts);
        if self.puntos.len() > ini {
            self.subs.push((ini, self.puntos.len(), true));
        }
    }

    pub fn rectangulo(&mut self, c: &Caja) {
        self.poligono(c.esquinas());
    }

    /// El mismo path con todos los puntos transformados (las curvas ya están aplanadas).
    pub fn transformado(&self, m: &Matriz) -> Trayecto {
        Trayecto {
            puntos: self.puntos.iter().map(|&p| m.aplicar(p)).collect(),
            subs: self.subs.clone(),
            abierto: self.abierto,
            suaves: self.suaves.clone(),
            // Con un espejo cambiarían de signo.
            vueltas: Vec::new(),
        }
    }

    /// Si es un solo rectángulo alineado con los ejes.
    pub fn es_rectangulo(&self) -> bool {
        let mut utiles = self.subs.iter().filter(|s| s.1 - s.0 > 1);
        matches!((utiles.next(), utiles.next()), (Some(&(i, f, _)), None) if crate::lista::es_rect(&self.puntos[i..f]))
    }

    pub fn caja(&self) -> Caja {
        let mut c = Caja::VACIA;
        for &p in &self.puntos {
            c.meter(p);
        }
        c
    }
}
