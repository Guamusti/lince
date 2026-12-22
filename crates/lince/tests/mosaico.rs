//! Un mosaico tabulado tiene que dar lo mismo que sus celdas dibujadas una a una en la página.

mod comun;

use std::sync::Arc;

use comun::Pdf;
use lince::{Documento, FuenteMemoria};

const LADO: usize = 60;

fn dibujar(contenido: &str, caja: f64, paso: (f64, f64), matriz: &str, celda: &str) -> Vec<u8> {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let pags = p.reservar();
    let (px, py) = paso;
    let t = p.flujo(
        &format!(
            " /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 {caja} {caja}] /XStep {px} \
             /YStep {py} /Matrix [{matriz}] /Resources << >>"
        ),
        celda.as_bytes(),
    );
    let c = p.flujo("", contenido.as_bytes());
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 {LADO} {LADO}] /Contents {c} 0 R \
         /Resources << /Pattern << /P {t} 0 R >> >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    let d = Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir");
    d.dibujar(1, LADO as u32).expect("dibujar").rgb
}

/// Diferencia media y máxima.
fn compara(caja: f64, paso: (f64, f64), matriz: &str, celda: &str) -> (f64, u8) {
    let zona = "5 5 m 55 8 l 50 52 l 9 47 l h";
    let a = dibujar(&format!("/Pattern cs /P scn {zona} f"), caja, paso, matriz, celda);
    let mut s = format!("{zona} W n {matriz} cm\n");
    for j in -60..60 {
        for i in -60..60 {
            s += &format!("q 1 0 0 1 {} {} cm {celda} Q\n", i as f64 * paso.0, j as f64 * paso.1);
        }
    }
    let b = dibujar(&s, caja, paso, matriz, celda);
    assert!(b.iter().any(|&v| v < 200), "no se ha pintado nada");
    let d = || a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b));
    (d().map(f64::from).sum::<f64>() / a.len() as f64, d().max().unwrap_or(0))
}

#[test]
fn tabulado_igual_que_celda_a_celda() {
    // Piezas que no se tocan: compuestas una a una en la página también salen exactas.
    let dos = "1 0 0 rg 0.2 0.2 1 1 re f 0 0 1 rg 1.6 1.4 0.7 1.1 re f";
    for m in ["1 0 0 1 0 0", "0.9 0.5 -0.5 0.9 3.3 1.7", "1.3 0.2 0.4 -0.8 0 0", "0.4 0 0 0.4 0.1 0.1"] {
        let (media, max) = compara(3.0, (3.0, 3.0), m, dos);
        // En la más pequeña caen varias piezas en un píxel, y componerlas una a una no suma áreas.
        assert!(media < 1.0 && max <= 8, "{m}: {media} {max}");
    }
    // Paso negativo y distinto en cada eje, con hueco entre celdas.
    let (media, max) = compara(3.0, (-3.5, 4.1), "0.9 0.5 -0.5 0.9 3.3 1.7", dos);
    assert!(media < 0.6 && max <= 8, "{media} {max}");
}

#[test]
fn celdas_grandes_por_el_camino_normal() {
    // Celdas de más de 64 píxeles: se dibujan sin tabla.
    let (media, max) = compara(80.0, (80.0, 80.0), "1 0 0 1 -10 -10", "0 0.5 0 rg 20 20 30 25 re f");
    assert!(media < 0.2 && max <= 3, "{media} {max}");
}
