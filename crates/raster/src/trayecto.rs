use crate::Punto;

/// Un path ya en coordenadas de dispositivo (píxeles), con las curvas aplanadas.
#[derive(Debug, Clone, Default)]
pub struct Trayecto {
    /// Todos los puntos, seguidos.
    pub puntos: Vec<Punto>,
    /// Subpaths: (inicio, fin) en `puntos`, y si se cerró con `h`.
    pub subs: Vec<(usize, usize, bool)>,
    abierto: Option<usize>,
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
        self.subs.clear();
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
        let dd = |a: Punto, b: Punto, c: Punto| ((a.x - 2.0 * b.x + c.x).powi(2) + (a.y - 2.0 * b.y + c.y).powi(2)).sqrt();
        let m = dd(p0, p1, p2).max(dd(p1, p2, p3));
        let n = (0.75 * m / TOLERANCIA).sqrt().ceil();
        let n = if n.is_finite() { n.clamp(1.0, TOPE_SEGMENTOS) as usize } else { 1 };
        for i in 1..n {
            let t = i as f64 / n as f64;
            let u = 1.0 - t;
            let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            self.puntos.push(Punto::new(
                a * p0.x + b * p1.x + c * p2.x + d * p3.x,
                a * p0.y + b * p1.y + c * p2.y + d * p3.y,
            ));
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
}
