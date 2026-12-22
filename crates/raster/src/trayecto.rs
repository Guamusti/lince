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
pub const TOLERANCIA: f64 = 0.05;
/// Hasta esta flecha basta una sola cuerda, que no compensa el área que quita.
const RECTA: f64 = 0.01;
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
        if (p1 == p0 || p1 == p3) && (p2 == p3 || p2 == p0) {
            self.puntos.push(p3); // no se sale del segmento
            return;
        }
        // Fórmula de Wang: n segmentos bastan para un error ≤ TOLERANCIA.
        let (dx1, dy1) = (p0.x - 2.0 * p1.x + p2.x, p0.y - 2.0 * p1.y + p2.y);
        let (dx2, dy2) = (p1.x - 2.0 * p2.x + p3.x, p1.y - 2.0 * p2.y + p3.y);
        let m2 = (dx1 * dx1 + dy1 * dy1).max(dx2 * dx2 + dy2 * dy2);
        if 0.75 * 0.75 * m2 <= RECTA * RECTA {
            self.puntos.push(p3); // un solo segmento
            return;
        }
        let m = m2.sqrt();
        let n = (0.75 * m / TOLERANCIA).sqrt().ceil();
        let n = if n.is_finite() { n.clamp(2.0, TOPE_SEGMENTOS) as usize } else { 1 };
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
            // Las cuerdas van por dentro de la curva y le quitan área: en cada una, los 2/3 de su flecha,
            // -B''/(8n²), por su largo. Los puntos se sacan esos 2/3, y el área queda con error O(1/n⁴).
            let k = 0.5 * inv * inv;
            for i in 1..n {
                let t = i as f64 * inv;
                self.puntos.push(Punto::new(
                    ((ax * t + bx) * t + cx) * t + p0.x - (ax * t + bx / 3.0) * k,
                    ((ay * t + by) * t + cy) * t + p0.y - (ay * t + by / 3.0) * k,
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

    /// Empieza un trozo de path que sigue a otro, cuyo punto actual es `p`. Se une a él con [`Self::unir`].
    pub fn seguir(&mut self, p: Punto) {
        self.vaciar();
        self.abierto = Some(0);
        self.puntos.push(p);
    }

    /// Deja un trozo de path como queda cuando lo que viene detrás empieza un subpath.
    pub fn cerrar_trozo(&mut self) {
        if let Some(ini) = self.abierto
            && self.puntos.len() - ini == 1
        {
            self.puntos.pop();
            self.abierto = None;
        }
        self.cerrar_sub(false);
        self.suaves.truncate(self.puntos.len());
    }

    /// Añade el trozo de path que va detrás. Si `sigue`, empezó con [`Self::seguir`] en el punto actual de este; si
    /// no, con un `m` o un `re`. El resultado es el del path entero hecho de una vez.
    pub fn unir(&mut self, o: &Trayecto, sigue: bool) {
        if o.puntos.is_empty() {
            return;
        }
        let sigue = sigue && self.abierto.is_some();
        if !sigue {
            self.cerrar_trozo();
        }
        let ini = self.abierto;
        // El primer punto del otro ya está.
        let salta = sigue as usize;
        let base = self.puntos.len() - salta;
        if !o.suaves.is_empty() {
            self.suaves.resize(base + salta, false);
            self.suaves.extend_from_slice(o.suaves.get(salta..).unwrap_or(&[]));
        }
        self.puntos.extend_from_slice(&o.puntos[salta..]);
        let desde = |i: usize| if sigue && i == 0 { ini.unwrap_or(base) } else { i + base };
        self.subs.extend(o.subs.iter().map(|&(i, f, c)| (desde(i), f + base, c)));
        self.abierto = o.abierto.map(desde);
        self.vueltas.clear();
    }

    /// Se queda con el principio del trozo que va detrás, que empezó con [`Self::seguir`]: lo que sigue su
    /// último subpath. Lo que le quede empieza un subpath.
    pub fn completar(&mut self, o: &mut Trayecto) {
        match o.subs.first() {
            Some(&(_, f, c)) => {
                let mut t = Trayecto { puntos: o.puntos[..f].to_vec(), subs: vec![(0, f, c)], ..Trayecto::default() };
                t.suaves.extend_from_slice(&o.suaves[..f.min(o.suaves.len())]);
                self.unir(&t, true);
                o.subs.remove(0);
            }
            None => {
                self.unir(o, true);
                o.vaciar();
            }
        }
    }

    /// Añade algunos subpaths de otro path, tal cual.
    pub fn copiar(&mut self, o: &Trayecto, subs: std::ops::Range<usize>) {
        for &(i, f, c) in &o.subs[subs] {
            let ini = self.puntos.len();
            self.puntos.extend_from_slice(&o.puntos[i..f]);
            if o.suaves.len() > i {
                self.suaves.resize(ini, false);
                self.suaves.extend_from_slice(&o.suaves[i..f.min(o.suaves.len())]);
            }
            self.subs.push((ini, self.puntos.len(), c));
        }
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

    pub fn vueltas(&self, sub: usize) -> i8 {
        self.vueltas.get(sub).copied().unwrap_or(0)
    }

    /// Si todos los subpaths están marcados como simples.
    pub fn marcado(&self) -> bool {
        self.vueltas.len() >= self.subs.len() && self.vueltas.iter().all(|&v| v != 0)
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
