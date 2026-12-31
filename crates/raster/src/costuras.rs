//! Costuras: dos polígonos que comparten un lado a medio píxel dejan ver el fondo por él, porque componer dos
//! coberturas parciales no las suma. Pasa con degradados hechos a tiras, tablas y rayados.

use std::collections::HashMap;

use crate::banda::Listas;
use crate::lista::{Lista, Op};
use crate::{Geo, Punto};

/// Pinturas hasta las que se busca: con más, pintar más fino costaría demasiado.
const TOPE_PINTURAS: usize = 1 << 14;
/// Puntos de un path hasta los que se mira.
const PUNTOS: usize = 8;
/// Lados compartidos a partir de los que compensa.
const MINIMO: usize = 8;
/// Área máxima de bandas con costuras para sobremuestrear a 4×4 (2 Mpx).
const AREA_FINO_4: usize = 0x20_0000;
/// Área máxima de lienzo completo para sobremuestrear a 4×4 (8 Mpx).
const AREA_LIENZO_4: usize = 0x80_0000;
/// Área máxima de bandas con costuras para sobremuestrear a 2×2 (4 Mpx).
const AREA_FINO_2: usize = 0x40_0000;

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

/// Va mirando listas y dice si, vengan las que vengan detrás, [`plan_costuras`] dará que no. `pinturas`: las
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

/// Plan de sobremuestreo por costuras: factor (`2` o `4`) y máscara de qué bandas tocan lados compartidos.
/// Devuelve `None` si no hay suficientes lados compartidos o si el área afectada es demasiado grande.
pub(crate) fn plan_costuras(
    listas: Listas,
    y0: usize,
    ancho: usize,
    alto: usize,
    filas_banda: usize,
) -> Option<(usize, Vec<bool>)> {
    if ancho == 0 || alto == 0 || filas_banda == 0 {
        return None;
    }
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
            _ => return None,
        }
        if n >= TOPE_PINTURAS {
            return None;
        }
    }
    if candidatos < MINIMO {
        return None;
    }
    let n_bandas = alto.div_ceil(filas_banda);
    let mut bandas = vec![false; n_bandas];
    // Valor guardado por lado: grupo > 0 si pertenece a un bloque de tiras del mismo color que `pintar_tiras`
    // ya suma analíticamente a 1×1; 0 para el resto. Los lados compartidos dentro del mismo grupo no dejan costura.
    let mut vistos: HashMap<[i32; 4], u32> = HashMap::with_capacity(candidatos * 4);
    let mut comunes = 0;
    let y0f = y0 as f64;
    let max_b = n_bandas.saturating_sub(1);
    let mut intervalos = Vec::new();
    let min_largo = (ancho as f64 * 0.5).max(2.0);
    let mut pares: Vec<(u32, u32)> = Vec::new();
    let mut bloques: Vec<(usize, usize)> = Vec::new();
    let mut li = 0;
    while li < listas.len() {
        if !listas[li].0.golpe && listas[li].1.estado().is_empty() {
            let ini = pares.len();
            while li < listas.len() && !listas[li].0.golpe && listas[li].1.estado().is_empty() {
                let l = &listas[li].0;
                pares.extend((0..l.ops.len() as u32).map(|op| (li as u32, op)));
                li += 1;
            }
            bloques.push((ini, pares.len()));
        } else {
            let ini = pares.len();
            let l = &listas[li].0;
            pares.extend((0..l.ops.len() as u32).map(|op| (li as u32, op)));
            bloques.push((ini, pares.len()));
            li += 1;
        }
    }
    let mut sig_grupo = 1u32;
    for (b0, b1) in bloques {
        let trozo = &pares[b0..b1];
        let mut idx = 0;
        while idx < trozo.len() {
            let (n, tipo) = if trozo.len() - idx >= 2 && !listas[trozo[idx].0 as usize].0.golpe {
                tiras_multi(listas, &trozo[idx..], ancho, &mut intervalos)
            } else {
                (1, TipoTiras::Ninguna)
            };
            let mut sumar = tipo == TipoTiras::Lisas;
            if sumar {
                // Garantizar que cualquier subconjunto que caiga en una banda también cumple el largo mínimo.
                sumar = trozo[idx..idx + n].iter().all(|&(lk, ok)| {
                    let l = &listas[lk as usize].0;
                    let Op::Pintar(g, _) = &l.ops[ok as usize] else { return false };
                    let Some(p) = l.subs(g).next() else { return false };
                    let a = (p[1].x - p[0].x).hypot(p[1].y - p[0].y);
                    let b = (p[3].x - p[0].x).hypot(p[3].y - p[0].y);
                    a.max(b) >= min_largo
                });
            }
            let grupo = if sumar {
                let g = sig_grupo;
                sig_grupo = sig_grupo.saturating_add(1);
                g
            } else {
                0
            };
            for &(lk, ok) in &trozo[idx..idx + n] {
                let l = &listas[lk as usize].0;
                let Op::Pintar(g, t) = &l.ops[ok as usize] else { continue };
                if es_blanco(t) || !pocos_puntos(l, g) {
                    continue;
                }
                for p in l.subs(g) {
                    for (i, &a) in p.iter().enumerate() {
                        let b = p[(i + 1) % p.len()];
                        if let Some(k) = clave(a, b) {
                            match vistos.entry(k) {
                                std::collections::hash_map::Entry::Vacant(e) => {
                                    e.insert(grupo);
                                }
                                std::collections::hash_map::Entry::Occupied(mut e) => {
                                    if grupo != 0 && *e.get() == grupo {
                                        continue;
                                    }
                                    *e.get_mut() = 0;
                                    comunes += 1;
                                    let ya = (a.y.min(b.y) - 1.0 - y0f).floor().max(0.0) as usize / filas_banda;
                                    let yb = (a.y.max(b.y) + 1.0 - y0f).ceil().max(0.0) as usize / filas_banda;
                                    if ya < n_bandas {
                                        for m in &mut bandas[ya..=yb.min(max_b)] {
                                            *m = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            idx += n;
        }
    }
    if comunes < MINIMO {
        return None;
    }
    let tocadas = bandas.iter().filter(|&&b| b).count();
    if tocadas == 0 {
        return None;
    }
    let filas_afectadas = (tocadas * filas_banda).min(alto);
    let area_costuras = ancho.saturating_mul(filas_afectadas);
    let area_total = ancho.saturating_mul(alto);
    let fino = if area_costuras <= AREA_FINO_4 && area_total <= AREA_LIENZO_4 {
        4
    } else if area_costuras <= AREA_FINO_2 {
        2
    } else {
        return None;
    };
    Some((fino, bandas))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TipoTiras {
    Ninguna,
    Lisas,
    Pintadas,
}

/// Tiras consecutivas de igual color (o rectángulos adyacentes pintados con imagen/sombreado).
/// Proyectadas sobre la normal del primer lado largo, sus intervalos deben ser disjuntos en cualquier orden.
/// Devuelve también cuántas se comprobaron si falló, para no volver a ordenar cada sufijo.
pub(crate) fn tiras(l: &Lista, ids: &[u32], ancho: usize, intervalos: &mut Vec<(f64, f64)>) -> (usize, TipoTiras) {
    let min_lisa = (ancho as f64 * 0.5).max(2.0);
    let (n, ok) = tiras_por(ids, |&i| pieza_de(l, i), min_lisa, intervalos);
    if ok {
        return (n, TipoTiras::Lisas);
    }
    if pieza_pintada(l, ids[0]).is_some() {
        let (np, okp) = tiras_por(ids, |&i| pieza_pintada(l, i), 2.0, intervalos);
        if okp {
            return (np, TipoTiras::Pintadas);
        }
        return (np, TipoTiras::Ninguna);
    }
    (n, TipoTiras::Ninguna)
}

/// Lo mismo que [`tiras`] pero sobre pares `(lista, op)` que cruzan varias listas consecutivas.
pub(crate) fn tiras_multi(
    listas: Listas,
    pares: &[(u32, u32)],
    ancho: usize,
    intervalos: &mut Vec<(f64, f64)>,
) -> (usize, TipoTiras) {
    let min_lisa = (ancho as f64 * 0.5).max(2.0);
    let (n, ok) = tiras_por(pares, |&(li, oi)| pieza_de(&listas[li as usize].0, oi), min_lisa, intervalos);
    if ok {
        return (n, TipoTiras::Lisas);
    }
    let (li0, oi0) = pares[0];
    if pieza_pintada(&listas[li0 as usize].0, oi0).is_some() {
        let (np, okp) = tiras_por(pares, |&(li, oi)| pieza_pintada(&listas[li as usize].0, oi), 2.0, intervalos);
        if okp {
            return (np, TipoTiras::Pintadas);
        }
        return (np, TipoTiras::Ninguna);
    }
    (n, TipoTiras::Ninguna)
}

fn pieza_de(l: &Lista, i: u32) -> Option<(&[Punto], [f32; 3])> {
    let Op::Pintar(g, t) = &l.ops[i as usize] else { return None };
    if t.extra.is_some() || g.forma == crate::lista::Forma::General || g.sub1 != g.sub0 + 1 {
        return None;
    }
    let p = l.subs(g).next()?;
    (p.len() == 4).then_some((p, t.rgb))
}

fn pieza_pintada(l: &Lista, i: u32) -> Option<(&[Punto], [f32; 3])> {
    let Op::Pintar(g, t) = &l.ops[i as usize] else { return None };
    if g.forma != crate::lista::Forma::Rect || g.sub1 != g.sub0 + 1 {
        return None;
    }
    let ex = t.extra.as_deref()?;
    if ex.pintor.is_none() || ex.mezcla != crate::Mezcla::Normal || ex.mascara.is_some() {
        return None;
    }
    let p = l.subs(g).next()?;
    (p.len() == 4).then_some((p, [0.0; 3]))
}

fn tiras_por<'a, T>(
    items: &[T],
    pieza: impl Fn(&T) -> Option<(&'a [Punto], [f32; 3])>,
    min_largo: f64,
    intervalos: &mut Vec<(f64, f64)>,
) -> (usize, bool) {
    let Some((p, rgb)) = pieza(&items[0]) else { return (1, false) };
    let lado = |q: Punto| (q.x - p[0].x, q.y - p[0].y);
    let (a, b) = (lado(p[1]), lado(p[3]));
    let (dx, dy) = if a.0.hypot(a.1) > b.0.hypot(b.1) { a } else { b };
    let largo = dx.hypot(dy);
    // Evitar barrer la banda entera por cada par de figuras pequeñas.
    if largo < min_largo || !largo.is_finite() {
        return (1, false);
    }
    let (nx, ny) = (-dy / largo, dx / largo);
    intervalos.clear();
    for item in items.iter().take(4096) {
        let Some((pts, color)) = pieza(item) else { break };
        if color != rgb {
            break;
        }
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for q in pts {
            let d = (q.x - p[0].x) * nx + (q.y - p[0].y) * ny;
            min = min.min(d);
            max = max.max(d);
        }
        if !(max - min >= 0.01 && max - min < largo && min.is_finite() && max.is_finite()) {
            break;
        }
        intervalos.push((min, max));
    }
    let n = intervalos.len();
    if n < 2 {
        return (1, false);
    }
    intervalos.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    // Las coordenadas y el grosor se redondean por separado en el PDF. Admitir
    // una junta de hasta una cienmilésima de píxel limita el error de área por lado.
    let mut vecinas = false;
    for par in intervalos.windows(2) {
        let hueco = par[1].0 - par[0].1;
        if hueco < -1e-5 {
            return (n, false);
        }
        vecinas |= hueco < std::f64::consts::SQRT_2;
    }
    (n, vecinas)
}
