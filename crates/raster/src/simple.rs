//! Paths simples: ningún lado toca a otro y cada punto del plano tiene 0 vueltas o, siempre, las mismas ±1.
//!
//! En ellos la suma de áreas con signo de los lados ya es la cobertura exacta con cualquier regla, sin ordenar
//! aristas ni buscar cruces. La propiedad no depende de la posición ni de la escala, así que en un glifo se
//! comprueba una vez y vale para todas las veces que se pinte.

use crate::{Punto, Trayecto};

/// Comparaciones por lado, de media, hasta las que se busca (con cadenas enteras o con partes suyas). Con más se da por no simple: la prueba no puede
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

/// Lados seguidos de un contorno que no cambian de sentido ni en x ni en y: entre ellos no se cruzan, y su
/// caja, y la de cualquier parte suya, es la de sus extremos.
struct Cadena {
    ini: usize,
    fin: usize,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

fn partir(lados: &[Lado]) -> Vec<Cadena> {
    let mut v = Vec::with_capacity(lados.len() / 8 + 4);
    let signo = |d: f64| (d > 0.0) as i32 - (d < 0.0) as i32;
    let mut ini = 0;
    while ini < lados.len() {
        let a = &lados[ini];
        let (mut sx, mut sy) = (0, 0);
        let mut fin = ini;
        while let Some(l) = lados.get(fin).filter(|l| l.contorno == a.contorno) {
            let (dx, dy) = (signo(l.q.x - l.p.x), signo(l.q.y - l.p.y));
            if dx * sx < 0 || dy * sy < 0 {
                break;
            }
            if dx != 0 {
                sx = dx;
            }
            if dy != 0 {
                sy = dy;
            }
            fin += 1;
        }
        let (p, q) = (a.p, lados[fin - 1].q);
        v.push(Cadena { ini, fin, x0: p.x.min(q.x), y0: p.y.min(q.y), x1: p.x.max(q.x), y1: p.y.max(q.y) });
        ini = fin;
    }
    v
}

/// Si dos cadenas van una detrás de otra y solo comparten el punto en que se unen. Es lo normal: al cambiar de
/// sentido en un solo eje, en el otro cada una queda a un lado del punto. `false` si hay que mirarlo.
fn solo_se_siguen(lados: &[Lado], contornos: &[(Punto, u32, i32)], a: &Cadena, b: &Cadena) -> bool {
    let sigue = |a: &Cadena, b: &Cadena| {
        let (u, v) = (&lados[a.fin - 1], &lados[b.ini]);
        let n = contornos[u.contorno as usize].1;
        // Las cajas solo coinciden en la recta que pasa por el punto, y el último lado de `a` sale de ella: como no
        // cambia de sentido, `a` ya no vuelve.
        u.contorno == v.contorno
            && (u.k + 1 == v.k || (v.k == 0 && u.k == n - 1))
            && (((a.x1 <= b.x0 || b.x1 <= a.x0) && u.p.x != u.q.x) || ((a.y1 <= b.y0 || b.y1 <= a.y0) && u.p.y != u.q.y))
    };
    // Con dos cadenas en el contorno se unen por los dos extremos.
    let dos = lados[a.ini].contorno == lados[b.ini].contorno
        && (a.fin - a.ini) + (b.fin - b.ini) == contornos[lados[a.ini].contorno as usize].1 as usize;
    !dos && (sigue(a, b) || sigue(b, a))
}

/// Si dos cadenas (o partes suyas) se tocan en algo que no sea el extremo que comparten los lados seguidos.
fn chocan(
    lados: &[Lado],
    contornos: &[(Punto, u32, i32)],
    (a0, a1): (usize, usize),
    (b0, b1): (usize, usize),
    pasos: &mut usize,
) -> bool {
    let (p, q, r, s) = (lados[a0].p, lados[a1 - 1].q, lados[b0].p, lados[b1 - 1].q);
    if p.x.max(q.x) < r.x.min(s.x)
        || r.x.max(s.x) < p.x.min(q.x)
        || p.y.max(q.y) < r.y.min(s.y)
        || r.y.max(s.y) < p.y.min(q.y)
    {
        return false;
    }
    if *pasos == 0 {
        return true;
    }
    *pasos -= 1;
    if a1 - a0 == 1 && b1 - b0 == 1 {
        let (a, b) = (&lados[a0], &lados[b0]);
        if a.contorno == b.contorno {
            let n = contornos[a.contorno as usize].1;
            if a.k.abs_diff(b.k) == 1 || a.k.abs_diff(b.k) == n - 1 {
                // Seguidos: comparten un extremo, y solo se tocan más si uno vuelve sobre el otro.
                let (u, v) = (Punto::new(a.q.x - a.p.x, a.q.y - a.p.y), Punto::new(b.q.x - b.p.x, b.q.y - b.p.y));
                return !(n > 2 && !(u.x * v.y == u.y * v.x && u.x * v.x + u.y * v.y < 0.0));
            }
        }
        return se_tocan(a, b);
    }
    // Se parte la que tiene más lados.
    if a1 - a0 >= b1 - b0 {
        let m = (a0 + a1) / 2;
        chocan(lados, contornos, (a0, m), (b0, b1), pasos) || chocan(lados, contornos, (m, a1), (b0, b1), pasos)
    } else {
        let m = (b0 + b1) / 2;
        chocan(lados, contornos, (a0, a1), (b0, m), pasos) || chocan(lados, contornos, (a0, a1), (m, b1), pasos)
    }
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
    let mut cadenas = partir(&lados);
    cadenas.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
    for (i, a) in cadenas.iter().enumerate() {
        for b in cadenas[i + 1..].iter().take_while(|b| b.y0 <= a.y1) {
            if pasos == 0 {
                return 0;
            }
            pasos -= 1;
            if a.x0 <= b.x1 && b.x0 <= a.x1 && !solo_se_siguen(&lados, &contornos, a, b) && chocan(&lados, &contornos, (a.ini, a.fin), (b.ini, b.fin), &mut pasos) {
                return 0;
            }
        }
    }
    if contornos.len() == 1 {
        return contornos[0].2 as i8;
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

    /// La definición, mirando todos los pares de lados.
    fn a_lo_bruto(pts: &[Punto]) -> bool {
        let n = pts.len();
        let l: Vec<Lado> = (0..n).map(|i| Lado { p: pts[i], q: pts[(i + 1) % n], contorno: 0, k: i as u32 }).collect();
        (0..n).all(|i| (i + 1..n).all(|j| j == i + 1 || (i == 0 && j == n - 1) || !se_tocan(&l[i], &l[j])))
    }

    #[test]
    fn cadenas_como_todos_los_pares() {
        // Flores con más o menos rizo: unas se cruzan consigo mismas y otras no.
        let (mut si, mut no) = (0, 0);
        for k in 0..400 {
            let (n, rizo) = (30 + k % 170, (k % 29) as f64 * 0.09);
            let pts: Vec<Punto> = (0..n)
                .map(|i| {
                    let t = i as f64 / n as f64 * std::f64::consts::TAU;
                    let r = 50.0 + 20.0 * (5.0 * t).sin() + (k % 7) as f64 * (23.0 * t).cos();
                    let a = t + rizo * (3.0 * t).cos();
                    Punto::new(r * a.cos(), r * a.sin())
                })
                .collect();
            let mut t = Trayecto::new();
            t.poligono(pts.iter().copied());
            let bruto = a_lo_bruto(&pts);
            assert_eq!(vueltas_de(&t) != 0, bruto, "{k}");
            if bruto { si += 1 } else { no += 1 }
        }
        assert!(si > 50 && no > 50, "{si} {no}");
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
