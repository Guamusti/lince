//! Paths simples: ningún lado toca a otro y cada punto del plano tiene 0 vueltas o, siempre, las mismas ±1.
//!
//! En ellos la suma de áreas con signo de los lados ya es la cobertura exacta con cualquier regla, sin ordenar
//! aristas ni buscar cruces. La propiedad no depende de la posición ni de la escala, así que en un glifo se
//! comprueba una vez y vale para todas las veces que se pinte.

use crate::{Punto, Trayecto};

/// Comparaciones por lado, de media, hasta las que se busca. Con más se da por no simple: la prueba no puede
/// costar más que lo que ahorra.
const PASOS: usize = 32;

#[derive(Clone, Copy)]
struct Lado {
    p: Punto,
    q: Punto,
    contorno: u32,
    /// Orden dentro de su contorno.
    k: u32,
}

/// De qué lado de la recta `a`-`b` cae `c`: el doble del área con signo.
fn giro(a: Punto, b: Punto, c: Punto) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

/// Si dos lados se tocan, aunque sea en un punto.
fn se_tocan(a: &Lado, b: &Lado) -> bool {
    if a.p.x.max(a.q.x) < b.p.x.min(b.q.x) || b.p.x.max(b.q.x) < a.p.x.min(a.q.x) {
        return false;
    }
    let (s, t) = (giro(a.p, a.q, b.p), giro(a.p, a.q, b.q));
    let (u, v) = (giro(b.p, b.q, a.p), giro(b.p, b.q, a.q));
    // Todo lo dudoso cuenta como contacto: solo se pierde velocidad.
    !(s * t > 0.0 || u * v > 0.0)
}

/// Si un solo contorno de pocos puntos es simple. Mira todos los pares de lados, sin reservar memoria.
pub(crate) fn simple_corto(pts: &[Punto]) -> bool {
    const TOPE: usize = 24;
    let Some(&u) = pts.last().filter(|_| pts.len() <= TOPE) else { return false };
    let mut lados = [Lado { p: u, q: u, contorno: 0, k: 0 }; TOPE];
    let (mut n, mut a) = (0, u);
    for &b in pts {
        if a != b {
            (lados[n].p, lados[n].q) = (a, b);
            n += 1;
        }
        a = b;
    }
    let lados = &lados[..n];
    n > 2
        && lados.iter().enumerate().all(|(i, a)| {
            let b = &lados[(i + 1) % n];
            let (u, v) = (Punto::new(a.q.x - a.p.x, a.q.y - a.p.y), Punto::new(b.q.x - b.p.x, b.q.y - b.p.y));
            // Seguidos: solo se tocan más si uno vuelve sobre el otro.
            let vuelve = u.x * v.y == u.y * v.x && u.x * v.x + u.y * v.y < 0.0;
            !vuelve && lados[i + 1..].iter().enumerate().all(|(j, b)| j == 0 || (i == 0 && i + 1 + j == n - 1) || !se_tocan(a, b))
        })
}

/// Las vueltas (+1 o -1) que tiene todo lo que encierra un path simple, contadas como en el escáner: +1 por
/// cada lado que baja (y creciente) a la izquierda del punto. 0 si no es simple o no encierra nada.
pub fn vueltas_de(t: &Trayecto) -> i8 {
    vueltas(t.puntos.len(), t.subtrayectos().map(|s| s.0))
}

/// Lo mismo, con los contornos sueltos y cuántos puntos suman.
pub(crate) fn vueltas<'a>(n: usize, subs: impl Iterator<Item = &'a [Punto]>) -> i8 {
    let mut lados: Vec<Lado> = Vec::with_capacity(n);
    // De cada contorno: un punto suyo, cuántos lados tiene y hacia dónde gira.
    let mut contornos: Vec<(Punto, u32, i32)> = Vec::new();
    for pts in subs {
        let contorno = contornos.len() as u32;
        let (mut k, mut area) = (0, 0.0);
        for (i, &p) in pts.iter().enumerate() {
            let q = pts[(i + 1) % pts.len()];
            if !p.es_finito() {
                return 0;
            }
            if p != q {
                lados.push(Lado { p, q, contorno, k });
                area += (p.x - pts[0].x) * (q.y - pts[0].y) - (q.x - pts[0].x) * (p.y - pts[0].y);
                k += 1;
            }
        }
        if k > 0 {
            if area == 0.0 {
                return 0;
            }
            // La integral del número de vueltas es -∮ x dy.
            contornos.push((pts[0], k, if area < 0.0 { 1 } else { -1 }));
        }
    }
    // Mirar cada contorno contra los demás cuesta contornos × lados.
    let mut pasos = PASOS * n.max(64);
    if contornos.len() > 1 {
        match pasos.checked_sub(contornos.len() * lados.len()) {
            Some(p) => pasos = p,
            None => return 0,
        }
    }
    let arriba = |l: &Lado| l.p.y.min(l.q.y);
    lados.sort_unstable_by(|a, b| arriba(a).total_cmp(&arriba(b)));
    for (i, a) in lados.iter().enumerate() {
        let abajo = a.p.y.max(a.q.y);
        for b in lados[i + 1..].iter().take_while(|b| arriba(b) <= abajo) {
            if pasos == 0 {
                return 0;
            }
            pasos -= 1;
            if a.contorno == b.contorno {
                let n = contornos[a.contorno as usize].1;
                if a.k.abs_diff(b.k) == 1 || a.k.abs_diff(b.k) == n - 1 {
                    // Seguidos: comparten un extremo, y solo se tocan más si uno vuelve sobre el otro.
                    let (u, v) = (Punto::new(a.q.x - a.p.x, a.q.y - a.p.y), Punto::new(b.q.x - b.p.x, b.q.y - b.p.y));
                    if n > 2 && !(u.x * v.y == u.y * v.x && u.x * v.x + u.y * v.y < 0.0) {
                        continue;
                    }
                    return 0;
                }
            }
            if se_tocan(a, b) {
                return 0;
            }
        }
    }
    // Sin contactos, las vueltas de los demás contornos son las mismas a lo largo de cada uno.
    let mut v = 0;
    for (c, &(p, _, suya)) in contornos.iter().enumerate() {
        let otras: i32 = lados
            .iter()
            .filter(|l| l.contorno != c as u32 && (l.p.y <= p.y) != (l.q.y <= p.y))
            .map(|l| {
                let baja = l.q.y > l.p.y;
                // A la izquierda del punto.
                let g = giro(l.p, l.q, p);
                if (g < 0.0) == baja { if baja { 1 } else { -1 } } else { 0 }
            })
            .sum();
        for w in [otras, otras + suya] {
            if w != 0 {
                if w.abs() > 1 || w == -v {
                    return 0;
                }
                v = w;
            }
        }
    }
    v as i8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn de(ps: &[&[(f64, f64)]]) -> i8 {
        let mut t = Trayecto::new();
        ps.iter().for_each(|p| t.poligono(p.iter().map(|&(x, y)| Punto::new(x, y))));
        vueltas_de(&t)
    }

    #[test]
    fn simples_y_no_simples() {
        // Con y hacia abajo, el lado izquierdo de este cuadro sube y el derecho baja.
        let (a, b): (&[_], &[_]) =
            (&[(0., 0.), (9., 0.), (9., 9.), (0., 9.)], &[(0., 0.), (0., 9.), (9., 9.), (9., 0.)]);
        assert_eq!((de(&[a]), de(&[b])), (-1, 1));
        let (c, d): (&[_], &[_]) =
            (&[(3., 3.), (6., 3.), (6., 6.), (3., 6.)], &[(3., 3.), (3., 6.), (6., 6.), (6., 3.)]);
        // Agujero al revés, y al derecho (dos vueltas dentro).
        assert_eq!((de(&[a, d]), de(&[b, c]), de(&[a, c]), de(&[b, d])), (-1, 1, 0, 0));
        // Una isla dentro del agujero, y dos cuadros sueltos de sentido contrario.
        assert_eq!(de(&[a, d, &[(4., 4.), (5., 4.), (5., 5.), (4., 5.)]]), -1);
        assert_eq!(de(&[a, &[(10., 0.), (10., 9.), (19., 9.), (19., 0.)]]), 0);
        // Lazo, contacto en un punto, lado común y pliegue.
        assert_eq!(de(&[&[(0., 0.), (9., 9.), (9., 0.), (0., 9.)]]), 0);
        assert_eq!(de(&[a, &[(9., 9.), (12., 9.), (12., 12.), (9., 12.)]]), 0);
        assert_eq!(de(&[a, &[(9., 0.), (12., 0.), (12., 9.), (9., 9.)]]), 0);
        assert_eq!(de(&[&[(0., 0.), (9., 0.), (4., 0.), (4., 5.)]]), 0);
        // Puntos repetidos al cerrar.
        assert_eq!(de(&[&[(0., 0.), (9., 0.), (9., 0.), (9., 9.), (0., 9.), (0., 0.)]]), -1);
    }
}
