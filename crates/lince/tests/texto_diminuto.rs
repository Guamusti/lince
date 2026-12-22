//! Los glifos que caben en un píxel se pintan por su área: tiene que dar lo mismo que sus contornos.

mod comun;

use std::sync::Arc;

use comun::Pdf;
use lince::{Documento, FuenteMemoria};

fn dibujar(contenido: &str) -> Vec<u8> {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let pags = p.reservar();
    let f = p.obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let c = p.flujo("", contenido.as_bytes());
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 20 20] /Contents {c} 0 R /Resources << /Font << /F {f} 0 R >> >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    let d = Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir");
    d.dibujar(1, 20).expect("dibujar").rgb
}

/// Una rejilla de rótulos, con el `Tj` o `TJ` dado y la matriz lineal dada.
fn rejilla(tam: f64, paso: f64, lineal: &str, mostrar: &str) -> String {
    let mut s = format!("BT /F {tam} Tf\n");
    let n = (20.0 / paso) as usize;
    for i in 0..n * n {
        let (x, y) = ((i % n) as f64 * paso, (i / n) as f64 * paso);
        s += &format!("{lineal} {x:.4} {y:.4} Tm {mostrar}\n");
    }
    s + "ET"
}

/// Con un recorte que no es un rectángulo (aunque cubra la página) no hay ruta rápida.
fn compara(contenido: &str) {
    let rapida = dibujar(contenido);
    let normal = dibujar(&format!("-50 -50 m 100 -50 l -50 100 l h W n {contenido}"));
    assert!(rapida.iter().any(|&v| v < 250), "no se ha pintado nada");
    let peor = rapida.iter().zip(&normal).map(|(a, b)| a.abs_diff(*b)).max();
    assert!(peor <= Some(2), "{contenido:.60}: {peor:?}");
}

#[test]
fn mismas_areas_que_los_contornos() {
    compara(&rejilla(0.2, 0.25, "1 0 0 1", "(8) Tj"));
    compara(&rejilla(0.06, 0.21, "1 0 0 1", "(Manzana 42) Tj"));
    compara(&rejilla(0.3, 0.4, "0 1 -1 0", "(ab) Tj"));
    // Letras de casi un píxel: unas caben y otras no.
    compara(&rejilla(1.1, 1.3, "1 0 0 1", "(Hg) Tj"));
}

#[test]
fn letras_montadas_no_se_pintan_dos_veces() {
    compara(&rejilla(0.2, 0.25, "1 0 0 1", "[(8) 556 (8) 556 (8)] TJ"));
    compara(&rejilla(0.2, 0.25, "1 0 0 1", "[(M) 300 (O)] TJ"));
    // Girado 30 grados, las cajas se montan aunque las letras no.
    compara(&rejilla(0.2, 0.4, "0.866 0.5 -0.5 0.866", "(ala) Tj"));
}
