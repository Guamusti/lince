//! Imágenes sin giro: en espejo, recortadas por los bordes y a escalas que no casan con los píxeles.

mod comun;

use std::sync::Arc;

use comun::Pdf;
use lince::{Documento, FuenteMemoria};

const LADO: usize = 60;
const W: usize = 23;
const H: usize = 17;

/// La imagen, con sus texeles en espejo si se pide, colocada con `m` en una página de 60 × 60.
fn dibujar(m: [f64; 6], espejo: (bool, bool)) -> Vec<u8> {
    let mut datos = Vec::new();
    for y in 0..H {
        for x in 0..W {
            let (x, y) = (if espejo.0 { W - 1 - x } else { x }, if espejo.1 { H - 1 - y } else { y });
            datos.extend([(x * 11) as u8, (y * 15) as u8, ((x * 7 + y * 31) % 256) as u8]);
        }
    }
    let mut p = Pdf::new();
    let cat = p.reservar();
    let pags = p.reservar();
    let i = p.flujo(
        &format!(" /Type /XObject /Subtype /Image /Width {W} /Height {H} /ColorSpace /DeviceRGB /BitsPerComponent 8"),
        &datos,
    );
    let [a, b, c, d, e, f] = m;
    let c = p.flujo("", format!("{a} {b} {c} {d} {e} {f} cm /I Do").as_bytes());
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 {LADO} {LADO}] /Contents {c} 0 R \
         /Resources << /XObject << /I {i} 0 R >> >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    let d = Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir");
    d.dibujar(1, LADO as u32).expect("dibujar").rgb
}

#[test]
fn espejos() {
    // Ampliada, reducida, y saliéndose por los cuatro lados.
    for (w, h, x, y) in [(41.3, 37.9, 5.7, 8.1), (11.9, 9.3, 20.2, 30.6), (90.5, 77.7, -13.3, -9.9), (300.0, 5.5, -200.4, 7.0)] {
        let normal = dibujar([w, 0.0, 0.0, h, x, y], (false, false));
        assert!(normal.iter().any(|&v| v < 250));
        for (ex, ey) in [(true, false), (false, true), (true, true)] {
            // Dar la vuelta a los texeles y a la matriz deja el mismo dibujo.
            let m = [if ex { -w } else { w }, 0.0, 0.0, if ey { -h } else { h }, if ex { x + w } else { x }, if ey { y + h } else { y }];
            let otra = dibujar(m, (ex, ey));
            let max = normal.iter().zip(&otra).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(max <= Some(1), "{w}×{h} {ex} {ey}: {max:?}");
        }
    }
}

/// Una imagen grande, que se lee por tandas y se descomprime a trozos en paralelo, igual que sin comprimir. Las filas
/// no casan con las tandas, y a veces faltan datos al final.
#[test]
fn grande_comprimida_igual_que_sin_comprimir() {
    let (w, h) = (1733, 1501);
    let mut z = 5u64;
    let mut datos = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            z = z.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let r = (z >> 58) as usize;
            datos.extend([(x / 8 + r) as u8, (y / 7 + r) as u8, ((x + y) / 14) as u8]);
        }
    }
    // Con el predictor PNG «Sub» en todas las filas.
    let previstos: Vec<u8> = datos
        .chunks(w * 3)
        .flat_map(|f| std::iter::once(1).chain((0..f.len()).map(|i| f[i].wrapping_sub(if i < 3 { 0 } else { f[i - 3] }))))
        .collect();
    let dibujar = |datos: &[u8], flate: bool, extra: &str| {
        let mut p = Pdf::new();
        let cat = p.reservar();
        let pags = p.reservar();
        let dic = format!(
            " /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 {extra}"
        );
        let i = if flate {
            let z = miniz_oxide::deflate::compress_to_vec_zlib(datos, 1);
            assert!(z.len() > 3 << 20, "no llega a repartirse: {}", z.len());
            p.flujo(&format!("{dic} /Filter /FlateDecode"), &z)
        } else {
            p.flujo(&dic, datos)
        };
        let c = p.flujo("", b"170 0 0 150 11 23 cm /I Do");
        let pag = p.obj(format!(
            "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 200 200] /Contents {c} 0 R /Resources << /XObject << /I {i} 0 R >> >> >>"
        ));
        p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
        p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
        let d = Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir");
        d.dibujar(1, 200).expect("dibujar").rgb
    };
    let entera = dibujar(&datos, false, "");
    assert!(entera.iter().filter(|&&v| v < 250).count() > 50_000);
    let peor = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max();
    assert!(peor(&entera, &dibujar(&datos, true, "")) <= Some(1));
    let parms = format!("/DecodeParms << /Predictor 15 /Colors 3 /Columns {w} >>");
    assert!(peor(&entera, &dibujar(&previstos, true, &parms)) <= Some(1), "con predictor");
    // Hasta la mitad de una fila.
    let corta = &datos[..w * 3 * 1200 + 1234];
    let faltan = dibujar(corta, false, "");
    assert!(faltan != entera);
    assert!(peor(&faltan, &dibujar(corta, true, "")) <= Some(1), "sin el final");
}
