//! Las rutas rápidas del rasterizador contra el camino general y contra muestreo a lo bruto.

use raster::{Caja, Capa, Lista, Matriz, Op, Pluma, Punto, Regla, Remate, Talleres, Tinta, Trayecto, Union, Indice, cobertura_de, pintar_en_bytes, pintar_listas, trazar};

struct Azar(u64);
impl Azar {
    fn f(&mut self, a: f64, b: f64) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        a + (b - a) * ((self.0 >> 11) as f64 / (1u64 << 53) as f64)
    }
}

fn poli(p: &[(f64, f64)]) -> Trayecto {
    let mut t = Trayecto::new();
    t.poligono(p.iter().map(|&(x, y)| Punto::new(x, y)));
    t
}

/// Número de vueltas por muestreo a lo bruto, con `n` × `n` muestras por píxel.
fn a_lo_bruto(t: &Trayecto, w: usize, h: usize, regla: Regla, n: usize) -> Vec<f32> {
    let mut v = vec![0.0; w * h];
    for j in 0..h * n {
        let y = (j as f64 + 0.5) / n as f64;
        for i in 0..w * n {
            let x = (i as f64 + 0.5) / n as f64;
            let mut k = 0;
            for (s, _) in t.subtrayectos() {
                for a in 0..s.len() {
                    let (p, q) = (s[a], s[(a + 1) % s.len()]);
                    if (p.y <= y) != (q.y <= y) && p.x + (q.x - p.x) * (y - p.y) / (q.y - p.y) < x {
                        k += if q.y > p.y { 1 } else { -1 };
                    }
                }
            }
            if regla.dentro(k) {
                v[j / n * w + i / n] += 1.0 / (n * n) as f32;
            }
        }
    }
    v
}

fn iguales(a: &[f32], b: &[f32], tol: f32, que: &str) {
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        assert!((x - y).abs() < tol, "{que}: celda {i}: {x} frente a {y}");
    }
}

#[test]
fn relleno_general_con_cruces_y_solapes() {
    let mut r = Azar(88172645463325252);
    for caso in 0..30 {
        let mut t = Trayecto::new();
        for _ in 0..1 + caso % 3 {
            let n = 3 + caso % 9;
            t.poligono((0..n).map(|_| Punto::new(r.f(-2.0, 10.0), r.f(-2.0, 10.0))).collect::<Vec<_>>());
        }
        for regla in [Regla::NoNulo, Regla::ParImpar] {
            iguales(&cobertura_de(&t, 8, 8, regla), &a_lo_bruto(&t, 8, 8, regla, 40), 0.03, &format!("caso {caso} {regla:?}"));
        }
    }
}

#[test]
fn convexo_igual_que_general() {
    let c = [(1.2, 0.3), (6.7, 1.1), (7.4, 4.9), (3.3, 7.8), (0.4, 5.0)];
    let rapido = cobertura_de(&poli(&c), 8, 8, Regla::NoNulo);
    // Un segundo subpath sin área obliga a ir por el camino general.
    let mut t = poli(&c);
    t.poligono([Punto::new(2.0, 2.0), Punto::new(3.0, 3.0), Punto::new(2.0, 2.0)]);
    iguales(&rapido, &cobertura_de(&t, 8, 8, Regla::NoNulo), 1e-5, "convexo");
    let area: f32 = rapido.iter().sum();
    let real: f64 = (0..5).map(|i| (c[i].0 * c[(i + 1) % 5].1 - c[(i + 1) % 5].0 * c[i].1) * 0.5).sum();
    assert!((area as f64 - real).abs() < 1e-3, "{area} {real}");
}

#[test]
fn tira_finisima_no_se_pierde() {
    // 0,004 px de alto: la cobertura es exactamente esa.
    let t = poli(&[(0.0, 3.2), (8.0, 3.2), (8.0, 3.204), (0.0, 3.204)]);
    let mut dos = t.clone();
    dos.poligono([Punto::new(0.0, 5.0), Punto::new(8.0, 5.0), Punto::new(8.0, 5.004), Punto::new(0.0, 5.004)]);
    for (c, f) in [(cobertura_de(&t, 8, 8, Regla::NoNulo), 3), (cobertura_de(&dos, 8, 8, Regla::NoNulo), 5)] {
        assert!((c[f * 8 + 2] - 0.004).abs() < 1e-5, "{}", c[f * 8 + 2]);
    }
}

#[test]
fn fila_densa_igual_que_exacta() {
    // Muchas agujas que se cruzan: suma de muchas veces el mismo path (misma unión).
    let mut r = Azar(1234567);
    let base: Vec<Vec<Punto>> = (0..40)
        .map(|_| {
            let (x, y) = (r.f(0.0, 16.0), r.f(0.0, 16.0));
            vec![Punto::new(x, y), Punto::new(r.f(0.0, 16.0), r.f(0.0, 16.0)), Punto::new(x + 0.3, y + 0.2)]
        })
        .map(|mut v: Vec<Punto>| {
            // Todas en el mismo sentido, para que no se anulen.
            if (v[1].x - v[0].x) * (v[2].y - v[0].y) < (v[1].y - v[0].y) * (v[2].x - v[0].x) {
                v.reverse();
            }
            v
        })
        .collect();
    let mut uno = Trayecto::new();
    base.iter().for_each(|b| uno.poligono(b.iter().copied()));
    let mut muchos = Trayecto::new();
    for _ in 0..3000 {
        base.iter().for_each(|b| muchos.poligono(b.iter().copied()));
    }
    let (a, b) = (cobertura_de(&uno, 16, 16, Regla::NoNulo), cobertura_de(&muchos, 16, 16, Regla::NoNulo));
    iguales(&a, &b, 0.08, "densa");
    let (sa, sb): (f32, f32) = (a.iter().sum(), b.iter().sum());
    assert!((sa - sb).abs() < 0.01 * sa, "{sa} {sb}");
}

fn pluma(grosor: f64, remate: Remate, union: Union) -> Pluma {
    Pluma { grosor, remate, union, limite_inglete: 10.0, guiones: vec![], fase: 0.0 }
}

fn area_trazo(t: &Trayecto, m: &Matriz, p: &Pluma, lado: usize) -> f64 {
    let mut s = Trayecto::new();
    let k = trazar(t, 0..t.subs.len(), m, p, &Caja::new(0.0, 0.0, lado as f64, lado as f64), &mut Default::default(), &mut s);
    cobertura_de(&s, lado, lado, Regla::NoNulo).iter().map(|&c| c as f64).sum::<f64>() * k
}

fn linea(p: &[(f64, f64)]) -> Trayecto {
    let mut t = Trayecto::new();
    t.mover(Punto::new(p[0].0, p[0].1));
    p[1..].iter().for_each(|&(x, y)| t.linea(Punto::new(x, y)));
    t.terminar();
    t
}

#[test]
fn trazos_con_remates_y_uniones() {
    let m = Matriz::IDENTIDAD;
    let t = linea(&[(10.0, 20.0), (30.0, 20.0)]);
    let pi = std::f64::consts::PI;
    for (r, extra) in [(Remate::Plano, 0.0), (Remate::Cuadrado, 16.0), (Remate::Redondo, 4.0 * pi)] {
        let a = area_trazo(&t, &m, &pluma(4.0, r, Union::Inglete), 40);
        assert!((a - 80.0 - extra).abs() < 0.05, "{r:?}: {a}");
    }
    // Una ele: dos brazos de 20 × 4 que comparten media esquina, más la unión.
    let ele = linea(&[(10.0, 30.0), (30.0, 30.0), (30.0, 10.0)]);
    for (u, extra) in [(Union::Bisel, 2.0), (Union::Inglete, 4.0), (Union::Redonda, pi)] {
        let a = area_trazo(&ele, &m, &pluma(4.0, Remate::Plano, u), 40);
        assert!((a - 156.0 - extra).abs() < 0.05, "{u:?}: {a}");
    }
    // Cerrado: un marco.
    let mut c = Trayecto::new();
    c.rectangulo(&Caja::new(10.0, 10.0, 30.0, 25.0));
    let a = area_trazo(&c, &m, &pluma(2.0, Remate::Plano, Union::Inglete), 40);
    assert!((a - (22.0 * 17.0 - 18.0 * 13.0)).abs() < 1e-3, "{a}");
}

#[test]
fn trazo_con_escala_no_uniforme() {
    // El path llega en píxeles; la pluma, en unidades de usuario: vertical gruesa, horizontal fina.
    let m = Matriz::new(4.0, 0.0, 0.0, 1.0, 0.0, 0.0);
    let a = area_trazo(&linea(&[(20.0, 5.0), (20.0, 35.0)]), &m, &pluma(2.0, Remate::Plano, Union::Inglete), 40);
    assert!((a - 240.0).abs() < 0.01, "{a}");
    let a = area_trazo(&linea(&[(5.0, 20.0), (35.0, 20.0)]), &m, &pluma(2.0, Remate::Plano, Union::Inglete), 40);
    assert!((a - 60.0).abs() < 0.01, "{a}");
}

#[test]
fn guiones_integrados_igual_que_uno_a_uno() {
    let m = Matriz::IDENTIDAD;
    let t = linea(&[(2.0, 20.0), (38.0, 24.0)]);
    let largo = (36.0f64 * 36.0 + 16.0).sqrt();
    for periodo in [6.0, 0.5, 0.06, 0.04, 1e-6] {
        for (remate, extra) in [(Remate::Plano, 0.0), (Remate::Cuadrado, 0.004)] {
            let mut p = pluma(0.004, remate, Union::Inglete);
            p.guiones = vec![periodo * 0.3, periodo * 0.7];
            p.fase = periodo * 0.1;
            let f = 0.3 + f64::min(extra / periodo, 0.7);
            let a = area_trazo(&t, &m, &p, 40);
            let e = f * largo * 0.004;
            assert!((a - e).abs() < 0.004 * (periodo + 0.02), "periodo {periodo} {remate:?}: {a} {e}");
        }
    }
}

#[test]
fn guiones_en_rectangulo_cerrado_doblan_la_esquina() {
    let mut t = Trayecto::new();
    t.rectangulo(&Caja::new(10.0, 10.0, 30.0, 30.0));
    let mut p = pluma(2.0, Remate::Plano, Union::Inglete);
    p.guiones = vec![4.0, 6.0];
    p.fase = 2.0; // medio guion a cada lado de cada esquina
    let mut s = Trayecto::new();
    trazar(&t, 0..1, &Matriz::IDENTIDAD, &p, &Caja::TODO, &mut Default::default(), &mut s);
    let c = cobertura_de(&s, 40, 40, Regla::NoNulo);
    for (x, y) in [(9, 9), (30, 9), (30, 30), (9, 30)] {
        assert!((c[y * 40 + x] - 1.0).abs() < 1e-4, "esquina {x},{y}: {}", c[y * 40 + x]);
    }
    assert!(c[9 * 40 + 15] < 1e-6, "hueco");
}

fn pintar(l: &mut Lista, w: usize, h: usize) -> Capa {
    let mut c = Capa::new(0, 0, w, h).expect("capa");
    let l = std::mem::take(l);
    let i = Indice::new(&l, 0, h);
    pintar_listas(&mut c, &[std::sync::Arc::new((l, i))], &Talleres::default(), &|n, f| (0..n).for_each(f));
    c
}

fn circulo(cx: f64, cy: f64, r: f64) -> Trayecto {
    let mut t = Trayecto::new();
    t.poligono((0..400).map(|i| {
        let a = i as f64 / 400.0 * std::f64::consts::TAU;
        Punto::new(cx + r * a.cos(), cy + r * a.sin())
    }));
    t
}

#[test]
fn recortes_encadenados_sin_halos() {
    // Muchos recortes por el mismo círculo y un relleno tras cada uno: el borde queda con la mezcla de
    // un solo recorte, no con la de cincuenta.
    let mut l = Lista::default();
    let todo = Caja::new(0.0, 0.0, 40.0, 40.0);
    let mut fondo = Trayecto::new();
    fondo.rectangulo(&todo);
    for i in 0..50 {
        let g = l.geo(&circulo(20.0, 20.0, 15.3), Regla::NoNulo).expect("geo");
        l.ops.push(Op::Recortar(g));
        let g = l.geo(&fondo, Regla::NoNulo).expect("geo");
        l.ops.push(Op::Pintar(g, Tinta::lisa([if i == 49 { 0.0 } else { 1.0 }, 0.0, 0.0], 1.0)));
    }
    let c = pintar(&mut l, 40, 40);
    let q = cobertura_de(&circulo(20.0, 20.0, 15.3), 40, 40, Regla::NoNulo);
    for (p, k) in c.px.iter().zip(&q) {
        assert!((p[3] - k).abs() < 0.01 && p[0].abs() < 1e-4, "{p:?} {k}");
    }
}

#[test]
fn recorte_anidado_y_restaurado() {
    let mut l = Lista::default();
    let rect = |l: &mut Lista, x0, y0, x1, y1| {
        let mut t = Trayecto::new();
        t.rectangulo(&Caja::new(x0, y0, x1, y1));
        l.geo(&t, Regla::NoNulo).expect("geo")
    };
    let g = rect(&mut l, 0.0, 0.0, 20.0, 20.0);
    l.ops.push(Op::Pintar(g, Tinta::lisa([0.0, 0.0, 1.0], 1.0)));
    l.ops.push(Op::Guardar);
    let g = rect(&mut l, 2.5, 2.25, 12.5, 18.0);
    l.ops.push(Op::Recortar(g));
    l.ops.push(Op::Guardar);
    let g = rect(&mut l, 7.5, 0.0, 30.0, 10.5);
    l.ops.push(Op::Recortar(g));
    let g = rect(&mut l, 0.0, 0.0, 20.0, 20.0);
    l.ops.push(Op::Pintar(g, Tinta::lisa([1.0, 0.0, 0.0], 1.0)));
    l.ops.push(Op::Restaurar);
    l.ops.push(Op::Restaurar);
    let g = rect(&mut l, 0.0, 19.0, 20.0, 20.0);
    l.ops.push(Op::Pintar(g, Tinta::lisa([0.0, 1.0, 0.0], 1.0)));
    let c = pintar(&mut l, 20, 20);
    let rojo = |x: usize, y: usize| c.px[y * 20 + x][0];
    assert!((rojo(9, 5) - 1.0).abs() < 1e-4);
    assert!((rojo(7, 5) - 0.5).abs() < 1e-4, "{}", rojo(7, 5));
    assert!((rojo(12, 5) - 0.5).abs() < 1e-4);
    assert!((rojo(9, 2) - 0.75).abs() < 1e-4);
    assert!((rojo(9, 10) - 0.5).abs() < 1e-4);
    assert!((rojo(12, 10) - 0.25).abs() < 1e-4);
    assert!(rojo(3, 5) == 0.0 && rojo(15, 5) == 0.0 && rojo(9, 15) == 0.0);
    assert!((c.px[19 * 20 + 4][1] - 1.0).abs() < 1e-6);
    assert!(c.px.iter().all(|p| (p[3] - 1.0).abs() < 1e-4));
}

#[test]
fn discos_igual_que_poligonos() {
    let mut r = Azar(99);
    for _ in 0..200 {
        let (x, y, ra) = (r.f(1.0, 7.0), r.f(1.0, 7.0), r.f(0.05, 0.49));
        let mut l = Lista::default();
        l.discos.push([x as f32, y as f32]);
        l.ops.push(Op::Discos(0, 1, ra as f32, Tinta::lisa([0.0; 3], 1.0)));
        let c = pintar(&mut l, 8, 8);
        let q = cobertura_de(&circulo(x, y, ra), 8, 8, Regla::NoNulo);
        for (p, k) in c.px.iter().zip(&q) {
            assert!((p[3] - k).abs() < 1e-3, "{x} {y} {ra}: {} {k}", p[3]);
        }
    }
}

/// Formas de lados rectos dentro de una fila: los lados horizontales cruzan huecos en x donde no hay
/// ningún otro lado.
#[test]
fn escalones_dentro_de_una_fila() {
    let mut a = Azar(7);
    for caso in 0..50 {
        let mut t = Trayecto::new();
        for _ in 0..1 + caso % 3 {
            // Un peine: baja y sube a alturas al azar.
            let (mut x, base) = (a.f(0.0, 2.0), a.f(0.0, 3.0));
            let mut p = vec![(x, base)];
            for _ in 0..4 {
                let y = a.f(0.0, 3.0);
                p.push((x, y));
                x += a.f(0.05, 1.5);
                p.push((x, y));
            }
            p.push((x, base));
            t.poligono(p.iter().map(|&(x, y)| Punto::new(x, y)));
        }
        for regla in [Regla::NoNulo, Regla::ParImpar] {
            let bruto = a_lo_bruto(&t, 9, 3, regla, 64);
            iguales(&cobertura_de(&t, 9, 3, regla), &bruto, 0.05, &format!("peine {caso}"));
        }
    }
}

/// Pinta un path por el camino menudo (si lo acepta) y por el normal, y los compara.
fn menudo_y_normal(t: &Trayecto, acepta: bool, que: &str) {
    let (mut a, mut b) = (Lista::default(), Lista::default());
    assert_eq!(a.menudo(t, [0.0; 3], 0.75), acepta, "{que}");
    if !acepta {
        assert!(a.is_empty(), "{que}");
        return;
    }
    let g = b.geo(t, Regla::NoNulo).expect("geo");
    b.ops.push(Op::Pintar(g, Tinta::lisa([0.0; 3], 0.75)));
    let (a, b) = (pintar(&mut a, 40, 40), pintar(&mut b, 40, 40));
    let peor = a.px.iter().zip(&b.px).map(|(p, q)| (p[3] - q[3]).abs()).fold(0.0, f32::max);
    assert!(peor < 1e-5, "{que}: {peor}");
}

#[test]
fn menudos_igual_que_el_camino_normal() {
    let mut z = Azar(99);
    for _ in 0..500 {
        // Triángulos en los dos sentidos, también asomando por los bordes.
        let (x, y) = (z.f(-3.0, 41.0), z.f(-3.0, 41.0));
        let t = poli(&[(x, y), (x + z.f(-2.0, 2.0), y + z.f(0.1, 2.0)), (x + z.f(-2.0, 2.0), y - z.f(0.1, 2.0))]);
        menudo_y_normal(&t, true, "triángulo");
    }
    // Cóncavo, pero sin cruces: una L.
    menudo_y_normal(&poli(&[(5.2, 5.1), (8.7, 5.1), (8.7, 6.4), (6.3, 6.4), (6.3, 8.8), (5.2, 8.8)]), true, "ele");
    // Con cruces, con doble vuelta y demasiado grande, no.
    menudo_y_normal(&poli(&[(5.0, 5.0), (8.0, 8.0), (8.0, 5.0), (5.0, 8.0)]), false, "lazo");
    menudo_y_normal(&poli(&[(5.0, 5.0), (8.0, 5.0), (8.0, 8.0), (5.0, 5.0), (8.0, 5.0), (8.0, 8.0)]), false, "doble");
    menudo_y_normal(&poli(&[(5.0, 5.0), (18.0, 5.0), (8.0, 8.0)]), false, "grande");
    // Dos piezas sin demostrar que son simples.
    let mut t = poli(&[(5.0, 5.0), (8.0, 5.0), (8.0, 8.0)]);
    t.poligono([(6.0, 5.0), (9.0, 5.0), (9.0, 8.0)].map(|p| Punto::new(p.0, p.1)));
    menudo_y_normal(&t, false, "dos piezas");
}

/// Los trazos de anillos sueltos se marcan como simples; montados, no. Tienen que cubrir lo mismo de las dos formas.
#[test]
fn anillos_sueltos_y_montados() {
    let p = pluma(1.0, Remate::Plano, Union::Inglete);
    let todo = Caja { x0: -10.0, y0: -10.0, x1: 60.0, y1: 60.0 };
    let rects = |paso: f64, al_reves: bool| {
        let mut t = Trayecto::new();
        for i in 0..16 {
            let (x, y) = (3.0 + (i % 4) as f64 * paso, 3.0 + (i / 4) as f64 * paso);
            let mut v = [(x, y), (x + 5.3, y + 0.2), (x + 5.0, y + 5.1), (x, y + 5.0)].map(|p| Punto::new(p.0, p.1));
            if al_reves && i % 3 == 0 {
                v.reverse();
            }
            t.poligono(v);
        }
        t
    };
    for m in [Matriz::IDENTIDAD, Matriz::new(1.0, 0.0, 0.0, -1.0, 0.0, 40.0), Matriz::new(1.1, 0.2, 0.0, -0.8, 0.0, 35.0)] {
        for (paso, sueltos) in [(8.5, true), (5.4, false)] {
            for al_reves in [false, true] {
                let t = rects(paso, al_reves);
                let (mut taller, mut sal) = (Default::default(), Trayecto::new());
                let mut en_px = Trayecto::new();
                for (s, _) in t.subtrayectos() {
                    en_px.poligono(s.iter().map(|&q| m.aplicar(q)));
                }
                trazar(&en_px, 0..en_px.subs.len(), &m, &p, &todo, &mut taller, &mut sal);
                // Torcidos, las cajas de una fila tocan las de la siguiente.
                assert_eq!(sal.marcado(), sueltos && m.b == 0.0, "paso {paso}, {m:?}");
                let bruto = a_lo_bruto(&sal, 40, 40, Regla::NoNulo, 32);
                iguales(&cobertura_de(&sal, 40, 40, Regla::NoNulo), &bruto, 0.04, "anillos");
            }
        }
    }
}

/// El pico de inglete entre dos curvas sale de sus tangentes, aunque se aplanen en pocos trozos.
#[test]
fn inglete_entre_curvas() {
    let mut r = Azar(2463534242);
    let pluma = Pluma { grosor: 3.0, remate: Remate::Plano, union: Union::Inglete, limite_inglete: 12.0, guiones: vec![], fase: 0.0 };
    for caso in 0..60 {
        // Una curva entra en el vértice con una dirección, y la otra sale casi por donde vino.
        let v = Punto::new(30.0, 30.0);
        let (a, abre) = (r.f(0.0, std::f64::consts::TAU), r.f(0.2, 0.5));
        let mut curva = |a: f64| {
            let (l, m) = (r.f(3.0, 9.0), r.f(-7.0, 7.0));
            let (d, n) = (Punto::new(a.cos(), a.sin()), Punto::new(-a.sin(), a.cos()));
            let p = |x: f64, y: f64| Punto::new(v.x + d.x * x + n.x * y, v.y + d.y * x + n.y * y);
            [v, p(l, 0.0), p(l + 6.0, m), p(l + 9.0, m * 1.5)]
        };
        let (c1, c2) = (curva(a), curva(a + abre));
        let mut corta = Trayecto::new();
        corta.mover(c1[3]);
        corta.curva(c1[2], c1[1], c1[0]);
        corta.curva(c2[1], c2[2], c2[3]);
        corta.terminar();
        let mut larga = Trayecto::new();
        larga.mover(c1[3]);
        let en = |c: &[Punto; 4], t: f64| {
            let s = 1.0 - t;
            let k = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
            Punto::new((0..4).map(|i| c[i].x * k[i]).sum(), (0..4).map(|i| c[i].y * k[i]).sum())
        };
        (0..400).rev().for_each(|i| larga.linea(en(&c1, i as f64 / 400.0)));
        (1..=400).for_each(|i| larga.linea(en(&c2, i as f64 / 400.0)));
        larga.terminar();
        let cubre = |t: &Trayecto| {
            let mut s = Trayecto::new();
            trazar(t, 0..1, &Matriz::IDENTIDAD, &pluma, &Caja::TODO, &mut Default::default(), &mut s);
            cobertura_de(&s, 60, 60, Regla::NoNulo)
        };
        iguales(&cubre(&corta), &cubre(&larga), 0.25, &format!("caso {caso}"));
    }
}

/// Un dibujo al azar con muchos recortes convexos, `q`/`Q` y rellenos de todas clases. Con `normal`, lo mismo por el
/// camino general: los recortes no son convexos y ningún relleno es un rectángulo que lo tape todo.
fn recortado(semilla: u64, normal: bool, partida: usize) -> Capa {
    let (w, h) = (90, 130);
    let mut r = Azar(semilla);
    let mut listas = vec![Lista::default()];
    let mut abiertos = 0;
    for i in 0..400 {
        if partida > 0 && i % partida == partida - 1 {
            listas.push(Lista::default());
        }
        let l = listas.last_mut().expect("lista");
        match r.f(0.0, 10.0) as usize {
            0 | 1 => {
                l.ops.push(Op::Guardar);
                abiertos += 1;
            }
            2 | 3 if abiertos > 0 => {
                l.ops.push(Op::Restaurar);
                abiertos -= 1;
            }
            0..=6 => {
                // Casi todos lo contienen todo, o casi.
                let k = r.f(3.0, 9.0) as usize;
                let (cx, cy, radio, giro) = (r.f(35.0, 55.0), r.f(50.0, 80.0), r.f(60.0, 190.0), r.f(0.0, 6.0));
                let mut t = Trayecto::new();
                t.poligono((0..k).map(|i| {
                    let a = giro + i as f64 / k as f64 * std::f64::consts::TAU;
                    Punto::new(cx + radio * a.cos(), cy + radio * a.sin())
                }));
                if normal {
                    // Una punta sin área: deja de ser un solo polígono.
                    t.poligono([(1.0, 1.0), (5.0, 9.0), (1.0, 1.0)].map(|(x, y)| Punto::new(x, y)));
                }
                if let Some(g) = l.geo(&t, Regla::NoNulo) {
                    l.ops.push(Op::Recortar(g));
                }
            }
            q => {
                let mut t = Trayecto::new();
                if q == 9 {
                    let (x, y) = (r.f(-5.0, 80.0), r.f(-5.0, 120.0));
                    t.rectangulo(&Caja::new(x, y, x + r.f(1.0, 40.0), y + r.f(1.0, 40.0)));
                } else if normal {
                    t.poligono([(-900.0, -900.0), (2000.0, -900.0), (-900.0, 2000.0)].map(|(x, y)| Punto::new(x, y)));
                } else {
                    t.rectangulo(&Caja::new(-1.0, 0.0, 90.0, 131.0));
                }
                let color = [r.f(0.0, 1.0) as f32, r.f(0.0, 1.0) as f32, 0.5];
                let alfa = if r.f(0.0, 1.0) < 0.7 { 1.0 } else { 0.4 };
                let g = l.geo(&t, Regla::NoNulo).expect("geo");
                l.ops.push(Op::Pintar(g, Tinta::lisa(color, alfa)));
            }
        }
    }
    let mut c = Capa::new(0, 0, w, h).expect("capa");
    let listas: Vec<_> = listas
        .into_iter()
        .map(|l| {
            let i = Indice::new(&l, 0, h);
            std::sync::Arc::new((l, i))
        })
        .collect();
    pintar_listas(&mut c, &listas, &Talleres::default(), &|n, f| (0..n).for_each(f));
    c
}

#[test]
fn muchos_recortes_convexos_igual_que_el_camino_normal() {
    let mut vistos = 0;
    for semilla in 1..60 {
        let normal = recortado(semilla * 7919, true, 0);
        vistos += normal.px.iter().filter(|p| p[3] > 0.0).count();
        // De una vez, y en listas tan cortas que no llegan a los recortes con los que se miran las cuerdas.
        for partida in [0, 25, 150] {
            let c = recortado(semilla * 7919, false, partida);
            for (i, (a, b)) in c.px.iter().zip(&normal.px).enumerate() {
                let peor = (0..4).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max);
                assert!(peor < 0.02, "semilla {semilla}, partida {partida}, ({}, {}): {a:?} {b:?}", i % 90, i / 90);
            }
        }
    }
    assert!(vistos > 100_000, "{vistos}");
}

/// Una página de tramos opacos, píxeles sueltos, figuras y recortes. Con `opaco` menor que 1 nada queda pendiente de
/// escribirse: todo se compone píxel a píxel.
fn tramos(semilla: u64, (w, h): (usize, usize), opaco: f32, talleres: &Talleres) -> Vec<u8> {
    let mut r = Azar(semilla * 7919);
    let mut l = Lista::default();
    let mut abiertos = 0;
    for _ in 0..60 {
        let largo = if r.f(0.0, 1.0) < 0.3 { w as f64 * 1.2 } else { r.f(1.0, 200.0) };
        let (x, y) = (r.f(-20.0, w as f64), r.f(-9.0, h as f64));
        let (x1, y1) = (x + largo, y + r.f(0.5, h as f64));
        let mut t = Trayecto::new();
        match r.f(0.0, 10.0) as usize {
            0 => {
                l.ops.push(Op::Guardar);
                abiertos += 1;
                continue;
            }
            1 if abiertos > 0 => {
                l.ops.push(Op::Restaurar);
                abiertos -= 1;
                continue;
            }
            2 => {
                t.poligono([(x, y), (x1 + 90.0, y + 3.0), (x1, y1 + 30.0), (x - 30.0, y1)].map(|(x, y)| Punto::new(x, y)));
                if let Some(g) = l.geo(&t, Regla::NoNulo) {
                    l.ops.push(Op::Recortar(g));
                }
                continue;
            }
            3 => t.poligono([(x, y), (x1, y1), (x1, y), (x, y1)].map(|(x, y)| Punto::new(x, y))),
            4 => t.rectangulo(&Caja::new(x, y, x + 0.7, y + 0.7)),
            5 => t.rectangulo(&Caja::new(x.floor(), y.floor(), x.floor() + 1.0, y1)),
            6 => t.poligono([(x, y), (x1, y + 2.0), ((x + x1) / 2.0, y1)].map(|(x, y)| Punto::new(x, y))),
            _ => t.rectangulo(&Caja::new(x.floor(), y.floor(), x1.floor(), y1.floor())),
        }
        let color = [r.f(0.0, 1.0) as f32, r.f(0.0, 1.0) as f32, r.f(0.0, 1.0) as f32];
        let alfa = if r.f(0.0, 1.0) < 0.8 { opaco } else { 0.4 };
        if let Some(g) = l.geo(&t, Regla::NoNulo) {
            l.ops.push(Op::Pintar(g, Tinta::lisa(color, alfa)));
        }
    }
    let i = Indice::new(&l, 0, h);
    pintar_en_bytes::<3>((0, 0, w, h), &[std::sync::Arc::new((l, i))], talleres, &|n, f| (0..n).for_each(f), false).expect("bytes")
}

#[test]
fn lo_pendiente_igual_que_escribirlo_al_momento() {
    // Los talleres y los bytes de una página, sucios, sirven para la siguiente.
    let talleres = Talleres::default();
    for semilla in 1..150 {
        // Estrecha, justa, y tan ancha que las losetas son más largas.
        let marco = ([1, 90, 1024, 1025, 3000][semilla as usize % 5], [40, 16, 7][semilla as usize % 3]);
        let normal = tramos(semilla, marco, 1.0 - f32::EPSILON / 2.0, &Talleres::default());
        let v = tramos(semilla, marco, 1.0, &talleres);
        for (i, (a, b)) in v.iter().zip(&normal).enumerate() {
            let (x, y) = (i / 3 % marco.0, i / 3 / marco.0);
            assert!(a.abs_diff(*b) <= 1, "semilla {semilla}, {marco:?}, ({x}, {y}): {a} {b}");
        }
        talleres.reciclar(v);
        talleres.aligerar();
    }
}

#[test]
fn saltos_y_recortes_rectangulares_no_cambian_el_dibujo() {
    let (w, h) = (80, 64);
    let mut r = Azar(0x9e37_79b9_7f4a_7c15);
    let mut con_recortes = Lista::default();
    let mut referencia = Lista::default();
    for _ in 0..40 {
        let (x, y) = (r.f(4.0, 50.0), r.f(4.0, 44.0));
        let (dx, dy) = (r.f(2.0, 20.0), r.f(2.0, 16.0));
        // Ámbito vacío con recorte (sin pintura dentro): debe saltarse entero.
        con_recortes.ops.push(Op::Guardar);
        let mut vacio = Trayecto::new();
        vacio.rectangulo(&Caja::new(x, y, x + dx, y + dy));
        if let Some(g) = con_recortes.geo(&vacio, Regla::NoNulo) {
            con_recortes.ops.push(Op::Recortar(g));
        }
        con_recortes.ops.push(Op::Restaurar);

        // Ámbito con recorte rectangular que contiene por completo lo que se pinta dentro.
        let mut fig = Trayecto::new();
        fig.rectangulo(&Caja::new(x + 2.0, y + 2.0, x + dx - 1.0, y + dy - 1.0));
        let color = [r.f(0.0, 1.0) as f32, r.f(0.0, 1.0) as f32, r.f(0.0, 1.0) as f32];
        let tinta = Tinta::lisa(color, 0.7);

        con_recortes.ops.push(Op::Guardar);
        let mut marco = Trayecto::new();
        marco.rectangulo(&Caja::new(0.25, 0.25, w as f64 - 0.25, h as f64 - 0.25));
        if let Some(g) = con_recortes.geo(&marco, Regla::ParImpar) {
            con_recortes.ops.push(Op::Recortar(g));
        }
        if let Some(g) = con_recortes.geo(&fig, Regla::NoNulo) {
            con_recortes.ops.push(Op::Pintar(g, tinta.clone()));
        }
        con_recortes.ops.push(Op::Restaurar);

        if let Some(g) = referencia.geo(&fig, Regla::NoNulo) {
            referencia.ops.push(Op::Pintar(g, tinta));
        }
    }
    let i1 = Indice::new(&con_recortes, 0, h);
    let i2 = Indice::new(&referencia, 0, h);
    let a = pintar_en_bytes::<3>((0, 0, w, h), &[std::sync::Arc::new((con_recortes, i1))], &Talleres::default(), &|n, f| (0..n).for_each(f), false).expect("bytes");
    let b = pintar_en_bytes::<3>((0, 0, w, h), &[std::sync::Arc::new((referencia, i2))], &Talleres::default(), &|n, f| (0..n).for_each(f), false).expect("bytes");
    assert_eq!(a, b);
}
