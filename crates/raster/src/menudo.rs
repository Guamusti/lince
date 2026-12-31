//! Pinturas de unos pocos píxeles: su cobertura se calcula al momento y se guarda ya por píxel ([`Op::Motas`]), en
//! vez de guardar sus puntos para cuando se pinte su banda. Es la misma cuenta que hace el escáner con los paths
//! simples (véase `simple`), y con los que no lo son no se usa.

use crate::cobertura::{Arista, sumar};
use crate::lista::{Lista, Mota, Op, Tinta, es_convexo};
use crate::simple::simple_corto;
use crate::{Caja, Punto, Trayecto};

/// Píxeles por lado, como mucho.
const LADO: usize = 6;
/// Puntos de un path hasta los que se mira.
const PUNTOS: usize = 256;
/// Motas seguidas en una operación: con más, cada banda recorrería muchas que no son suyas.
const SEGUIDAS: u32 = 1024;

/// Una rejilla pequeña donde se suman áreas.
pub struct Menudo {
    x0: f64,
    y0: f64,
    ancho: usize,
    alto: usize,
    acc: [[f64; LADO + 3]; LADO],
}

impl Menudo {
    /// `None` si la caja es demasiado grande.
    pub fn new(c: &Caja) -> Option<Menudo> {
        let (x0, y0) = (c.x0.floor(), c.y0.floor());
        let (w, h) = (c.x1.ceil() - x0, c.y1.ceil() - y0);
        // Más lejos no hay páginas, y los índices tienen que caber.
        let cabe = w <= LADO as f64 && h <= LADO as f64 && x0.abs() < 1e9 && y0.abs() < 1e9;
        (cabe && !c.es_vacia()).then(|| Menudo {
            x0,
            y0,
            ancho: (w as usize).max(1),
            alto: (h as usize).max(1),
            acc: [[0.0; LADO + 3]; LADO],
        })
    }

    /// Algo que cae entero en el píxel de (`x`, `y`) y cubre `area` de él.
    pub fn mota(&mut self, x: f64, y: f64, area: f64) {
        let (i, j) = ((x - self.x0) as usize, (y - self.y0) as usize);
        if i < self.ancho && j < self.alto {
            self.acc[j][i] += area;
            self.acc[j][i + 1] -= area;
        }
    }

    /// Un contorno que forma parte de un path simple. Los de `signo` 1 y los de -1 se suman igual si es el de sus
    /// vueltas.
    pub fn contorno(&mut self, pts: &[Punto], signo: f64) {
        let Some(&u) = pts.last() else { return };
        let mut a = Punto::new(u.x - self.x0, u.y - self.y0);
        for p in pts {
            let b = Punto::new(p.x - self.x0, p.y - self.y0);
            if let Some(e) = Arista::entre(a, b) {
                let d = signo * e.dir as f64;
                let (mut y, mut x) = (e.y0, e.x0);
                let mut f = e.y0 as usize;
                while f < self.alto && y < e.y1 {
                    let s = e.y1.min((f + 1) as f64);
                    let xs = e.x(s);
                    sumar(&mut self.acc[f], self.ancho, &mut (0, 0), x, xs, (s - y) * d);
                    (x, y) = (xs, s);
                    f += 1;
                }
            }
            a = b;
        }
    }

    /// Lo pinta todo de una vez con un color liso.
    pub fn pintar(&self, l: &mut Lista, rgb: [f32; 3], alfa: f32) {
        self.pintar_con_caja(l, rgb, alfa, None);
    }

    fn pintar_con_caja(&self, l: &mut Lista, rgb: [f32; 3], alfa: f32, rect: Option<Caja>) {
        let ini = l.motas.len() as u32;
        for (j, fila) in self.acc[..self.alto].iter().enumerate() {
            let y = self.y0 + j as f64;
            let mut s = 0.0;
            for (i, a) in fila[..self.ancho].iter().enumerate() {
                s += a;
                let x = self.x0 + i as f64;
                let cubre = s.abs() as f32;
                if cubre >= 1e-6 && x >= 0.0 && y >= 0.0 {
                    let sub = rect.map_or(0, |r| {
                        let lx0 = (r.x0 - x).clamp(0.0, 1.0);
                        let lx1 = (r.x1 - x).clamp(0.0, 1.0);
                        let ly0 = (r.y0 - y).clamp(0.0, 1.0);
                        let ly1 = (r.y1 - y).clamp(0.0, 1.0);
                        let qx0 = (lx0 * 8.0).round() as u16;
                        let qx1 = (lx1 * 8.0).round() as u16;
                        let qy0 = (ly0 * 8.0).round() as u16;
                        let qy1 = (ly1 * 8.0).round() as u16;
                        if qx1 > qx0 && qy1 > qy0 {
                            0x8000 | qx0 | ((qx1 - qx0 - 1) << 3) | (qy0 << 6) | ((qy1 - qy0 - 1) << 9)
                        } else {
                            0
                        }
                    });
                    l.motas.push(Mota { x: x as u32, y: y as u32, cubre: cubre.min(1.0), sub });
                }
            }
        }
        let fin = l.motas.len() as u32;
        if ini == fin {
            return;
        }
        // Con la misma tinta que lo anterior, va en la misma operación.
        if let Some(Op::Motas(i, f, t)) = l.ops.last_mut()
            && *f == ini
            && fin - *i < SEGUIDAS
            && t.rgb == rgb
            && t.alfa == alfa
        {
            *f = fin;
        } else {
            l.ops.push(Op::Motas(ini, fin, Tinta::lisa(rgb, alfa)));
        }
    }
}

impl Lista {
    /// Rellena un path de un color liso si es menudo y simple. `false` si no lo es, y no se ha hecho nada.
    pub fn menudo(&mut self, t: &Trayecto, rgb: [f32; 3], alfa: f32) -> bool {
        if t.puntos.len() > PUNTOS || t.puntos.len() < 3 || !t.puntos.iter().all(|p| p.es_finito()) {
            return false;
        }
        let Some(mut m) = Menudo::new(&t.caja()) else { return false };
        let mut utiles = t.subtrayectos().filter(|s| s.0.len() > 2);
        let simple = match (utiles.next(), utiles.next()) {
            (None, _) => return true,
            (Some((p, _)), None) => es_convexo(p) || simple_corto(p),
            _ => t.marcado(),
        };
        if !simple {
            return false;
        }
        let rect = t.es_rectangulo().then(|| t.caja());
        for (k, (p, _)) in t.subtrayectos().enumerate().filter(|s| s.1.0.len() > 2) {
            m.contorno(p, if t.vueltas(k) < 0 { -1.0 } else { 1.0 });
        }
        m.pintar_con_caja(self, rgb, alfa, rect);
        true
    }
}
