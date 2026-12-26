//! Costuras: dos polígonos que comparten un lado a medio píxel dejan ver el fondo por él, porque componer dos
//! coberturas parciales no las suma. Pasa con degradados hechos a tiras, tablas y rayados.

use std::collections::HashSet;

use crate::banda::Listas;
use crate::lista::{Lista, Op};
use crate::{Geo, Punto};

/// Pinturas hasta las que se busca: con más, pintar más fino costaría demasiado.
const TOPE_PINTURAS: usize = 1 << 14;
/// Puntos de un path hasta los que se mira.
const PUNTOS: usize = 8;
/// Lados compartidos a partir de los que compensa.
const MINIMO: usize = 8;

/// Un lado, sin sentido y con los extremos redondeados. `None` si es corto o va justo entre dos píxeles.
fn clave(a: Punto, b: Punto) -> Option<[i32; 4]> {
    let entero = |v: f64| (v - v.round()).abs() < 1e-3;
    if (a.x - b.x).hypot(a.y - b.y) < 2.0 || (a.x == b.x && entero(a.x)) || (a.y == b.y && entero(a.y)) {
        return None;
    }
    let q = |p: Punto| [(p.x * 64.0).round() as i32, (p.y * 64.0).round() as i32];
    let (a, b) = (q(a), q(b));
    let (a, b) = if a <= b { (a, b) } else { (b, a) };
    Some([a[0], a[1], b[0], b[1]])
}

fn pocos_puntos(l: &Lista, g: &Geo) -> bool {
    g.sub1 == g.sub0 + 1 && l.fines[g.sub0 as usize] as usize - g.pt0 as usize <= PUNTOS
}

/// Va mirando listas y dice si, vengan las que vengan detrás, [`hay_costuras`] dará que no. `pinturas`: las
/// operaciones que lleva vistas.
pub(crate) fn descarta(pinturas: &mut usize, l: &Lista) -> bool {
    *pinturas += l.ops.len();
    let lisa = |o: &Op| match o {
        Op::Guardar | Op::Restaurar | Op::Recortar(_) | Op::Glifos(..) => true,
        Op::Pintar(_, t) => t.extra.is_none(),
        _ => false,
    };
    *pinturas > TOPE_PINTURAS || !l.ops.iter().all(lisa)
}

/// Si unas listas de colores lisos tienen bastantes lados compartidos.
pub(crate) fn hay_costuras(listas: Listas) -> bool {
    let ops = || listas.iter().flat_map(|l| l.0.ops.iter().map(move |o| (&l.0, o)));
    let es_blanco = |t: &crate::Tinta| t.alfa >= 1.0 && t.rgb[0] > 0.99 && t.rgb[1] > 0.99 && t.rgb[2] > 0.99;
    let mut candidatos = 0;
    for (n, (l, o)) in ops().enumerate() {
        match o {
            Op::Guardar | Op::Restaurar | Op::Recortar(_) | Op::Glifos(..) => {}
            Op::Pintar(g, t) if t.extra.is_none() => {
                if !es_blanco(t) {
                    candidatos += pocos_puntos(l, g) as usize;
                }
            }
            _ => return false,
        }
        if n >= TOPE_PINTURAS {
            return false;
        }
    }
    if candidatos < MINIMO {
        return false;
    }
    let mut vistos = HashSet::with_capacity(candidatos * 4);
    let mut comunes = 0;
    for (l, o) in ops() {
        let Op::Pintar(g, t) = o else { continue };
        if es_blanco(t) || !pocos_puntos(l, g) {
            continue;
        }
        for p in l.subs(g) {
            for (i, &a) in p.iter().enumerate() {
                if let Some(k) = clave(a, p[(i + 1) % p.len()])
                    && !vistos.insert(k)
                {
                    comunes += 1;
                }
            }
        }
        if comunes >= MINIMO {
            return true;
        }
    }
    false
}
