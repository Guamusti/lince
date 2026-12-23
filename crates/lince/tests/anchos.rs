//! Anchos de las fuentes compuestas que no vienen incrustadas.

mod comun;

use std::sync::Arc;

use comun::Pdf;
use lince::{Documento, FuenteMemoria};

/// `texto` (en UTF-16) con una fuente CJK sin incrustar, seguido de un cuadrado para ver dónde acaba.
fn dibujar(cmap: &str, w: &str, texto: &str) -> Vec<u8> {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let pags = p.reservar();
    let hija = p.obj(format!(
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /MSung-Light /DW 1000 /W [{w}] \
         /CIDSystemInfo << /Registry (Adobe) /Ordering (CNS1) /Supplement 3 >> >>"
    ));
    let f = p.obj(format!(
        "<< /Type /Font /Subtype /Type0 /BaseFont /MSung-Light /Encoding /{cmap} /DescendantFonts [{hija} 0 R] >>"
    ));
    let hex: String = texto.encode_utf16().map(|c| format!("{c:04x}")).collect();
    let c = p.flujo("", format!("BT /F 10 Tf 10 20 Td <{hex}> Tj /H 10 Tf (H) Tj ET").as_bytes());
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 100 40] /Contents {c} 0 R /Resources << /Font << /F {f} 0 R \
         /H << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    let d = Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir");
    d.dibujar(1, 1000).expect("dibujar").rgb
}

/// Dónde acaba la tinta, en puntos.
fn fin(rgb: &[u8]) -> f64 {
    let x = rgb.chunks(3000).filter_map(|f| f.chunks(3).rposition(|p| p[0] < 128)).max();
    x.expect("nada dibujado") as f64 / 10.0
}

/// Con un CMap de Unicode, `/W` se busca por el CID del ASCII (`i` es el 74) y no por el código (0x69).
#[test]
fn ascii_en_una_fuente_cjk() {
    // La H de Helvetica mide 7,2 y su palo derecho acaba en 6,5.
    let hasta = |w: &str, cmap: &str, t: &str| fin(&dibujar(cmap, w, t)) - 10.0 - 6.5;
    let w = "1 95 300 96 200 777 231 325 500";
    assert!((hasta(w, "UniCNS-UCS2-H", "iiii") - 12.0).abs() < 0.4);
    assert!((hasta(w, "UniCNS-UTF16-H", "iiii") - 12.0).abs() < 0.4);
    // Media anchura.
    assert!((hasta(w, "UniJIS-UCS2-HW-H", "iiii") - 20.0).abs() < 0.4);
    // Lo que no es ASCII, a anchura completa.
    assert!((hasta(w, "UniCNS-UCS2-H", "中文ii") - 26.0).abs() < 0.4);
    // Con Identity los códigos ya son CIDs: 0x69 = 105.
    assert!((hasta(w, "Identity-H", "iiii") - 31.1).abs() < 0.4);
}
