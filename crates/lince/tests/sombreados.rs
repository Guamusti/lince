//! Las rutas rápidas de los sombreados contra el mismo dibujo por el camino normal.

mod comun;

use std::sync::Arc;

use comun::Pdf;
use lince::{Documento, FuenteMemoria};

const LADO: usize = 200;

/// Una página de 200 × 200 llena con el sombreado que añade `poner`.
fn dibujar(poner: impl FnOnce(&mut Pdf) -> usize) -> Vec<u8> {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let pags = p.reservar();
    let s = poner(&mut p);
    let c = p.flujo("", b"/S sh");
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 {LADO} {LADO}] /Contents {c} 0 R /Resources << /Shading << /S {s} 0 R >> >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    let d = Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir");
    d.dibujar(1, LADO as u32).expect("dibujar").rgb
}

/// Las funciones con tabla y las que no la admiten dan el mismo color. En la página hay de sobra para que se haga.
#[test]
fn tabla_igual_que_funcion() {
    let exp = |n: f64, a: &str, b: &str| format!("<< /FunctionType 2 /Domain [0 1] /N {n} /C0 [{a}] /C1 [{b}] >>");
    let cose = |f: &str, limites: &str, codifica: &str| {
        format!("<< /FunctionType 3 /Domain [0 1] /Functions [{f}] /Bounds [{limites}] /Encode [{codifica}] >>")
    };
    let recta = exp(1.0, "0 1 0.2", "1 0 0.7");
    let casos = [
        (recta.clone(), "dup dup 1 exch sub exch 0.5 mul 0.2 add"),
        // Muy curvas, una con pendiente infinita al principio.
        (exp(9.0, "0 0 0", "1 1 1"), "9 exp dup dup"),
        (exp(0.3, "1 0 0", "0 1 0"), "0.3 exp dup 1 exch sub exch 0"),
        // Con saltos de color, y un tramo mucho más corto que un paso de la tabla.
        (
            cose(&format!("{} {} {}", exp(1.0, "0 0 0", "0 0 0"), exp(1.0, "1 0 0", "0 1 0"), exp(1.0, "0 0 1", "0 0 1")), "0.33331 0.7", "0 1 0 1 0 1"),
            "dup 0.33331 lt { pop 0 0 0 } { dup 0.7 lt { 0.33331 sub 0.36669 div dup 1 exch sub exch 0 } { pop 0 0 1 } ifelse } ifelse",
        ),
        // Del revés.
        (cose(&recta, "", "1 0"), "1 exch sub dup dup 1 exch sub exch 0.5 mul 0.2 add"),
    ];
    let formas = [
        "/ShadingType 2 /Coords [30 20 170 150]",
        "/ShadingType 2 /Coords [30 20 170 150] /Extend [true true]",
        "/ShadingType 3 /Coords [90 90 10 120 110 80]",
        "/ShadingType 3 /Coords [60 60 30 150 140 0] /Extend [true true]",
        "/ShadingType 3 /Coords [60 100 20 140 100 20] /Extend [true false]",
        "/ShadingType 3 /Coords [100 100 0 100 100 90] /Extend [false true]",
        // Nada que pintar.
        "/ShadingType 2 /Coords [50 50 50 50] /Extend [true true]",
    ];
    for (i, (f, programa)) in casos.iter().enumerate() {
        for forma in formas {
            let con = |f: &str| {
                dibujar(|p| {
                    let f = if f.starts_with("<<") {
                        p.obj(f)
                    } else {
                        let c = format!("{{ {f} }}");
                        p.flujo(" /FunctionType 4 /Domain [0 1] /Range [0 1 0 1 0 1]", c.as_bytes())
                    };
                    p.obj(format!("<< {forma} /ColorSpace /DeviceRGB /Function {f} 0 R >>"))
                })
            };
            let (tabla, funcion) = (con(f), con(programa));
            let peor = tabla.iter().zip(&funcion).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(peor <= Some(1), "función {i}, {forma}: {peor:?}");
            let blanca = tabla.iter().all(|&v| v == 255);
            assert_eq!(blanca, forma.contains("50 50 50 50"), "función {i}, {forma}");
        }
    }
}

/// Triángulos que se tapan unos a otros: en cada píxel manda el último que lo toca. Se miran los píxeles que ese cubre
/// enteros.
#[test]
fn malla_plegada_manda_el_ultimo() {
    let mut z = 7u64;
    let mut azar = |n: u64| {
        z = z.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (z >> 33) % n
    };
    // Cada triángulo, de un solo color. Los de cada tanda están juntos, en unos 14 píxeles, y las tandas se tapan unas a
    // otras; al principio, unos cuantos que ocupan toda la página.
    let mut datos = Vec::new();
    let mut tris = Vec::new();
    let mut tanda = (0, 0);
    for i in 0..5000 {
        let lado = if i < 5 { 65535 } else { 3200 };
        if i % 64 == 0 {
            tanda = (azar(9000), azar(9000));
        }
        let (x, y) = if i < 5 { (0, 0) } else { (20000 + tanda.0, 20000 + tanda.1) };
        let color = [azar(256) as u8, azar(256) as u8, azar(256) as u8];
        // Tres de las cuatro esquinas, más o menos.
        let v = [0, 1, 2].map(|k| {
            let k = (i + k) % 4;
            let (a, b) = ((k == 1 || k == 2) as u64, (k > 1) as u64);
            let (x, y) = (x + a * 3 * lado / 4 + azar(lado / 4), y + b * 3 * lado / 4 + azar(lado / 4));
            datos.push(0);
            datos.extend((x as u16).to_be_bytes());
            datos.extend((y as u16).to_be_bytes());
            datos.extend(color);
            (x as f64 / 65535.0 * 300.0 - 50.0, 250.0 - y as f64 / 65535.0 * 300.0)
        });
        tris.push((v, color));
    }
    let dic = format!(
        "<< /ShadingType 4 /ColorSpace /DeviceRGB /BitsPerCoordinate 16 /BitsPerComponent 8 /BitsPerFlag 8 \
         /Decode [-50 250 -50 250 0 1 0 1 0 1] /Length {} >>\nstream\n",
        datos.len()
    );
    let rgb = dibujar(|p| p.obj([dic.as_bytes(), &datos, b"\nendstream"].concat()));
    let mut mirados = 0;
    // Donde están las tandas.
    for y in 100..162 {
        for x in 38..100 {
            let c = (x as f64 + 0.5, y as f64 + 0.5);
            // Lo que se mete el centro del píxel en el triángulo.
            let hondo = |v: &[(f64, f64); 3]| {
                let cruz = |a: (f64, f64), b: (f64, f64), c: (f64, f64)| (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
                let s = cruz(v[0], v[1], v[2]).signum();
                (0..3)
                    .map(|i| (v[i], v[(i + 1) % 3]))
                    .map(|(a, b)| s * cruz(a, b, c) / (b.0 - a.0).hypot(b.1 - a.1))
                    .fold(f64::MAX, f64::min)
            };
            let ultimo = tris.iter().rev().map(|(v, color)| (hondo(v), color)).find(|(h, _)| *h > -0.75);
            if let Some((h, color)) = ultimo
                && h > 0.75
            {
                assert_eq!(rgb[(y * LADO + x) * 3..][..3], *color, "({x}, {y})");
                mirados += 1;
            }
        }
    }
    assert!(mirados > 1000, "{mirados}");
}
