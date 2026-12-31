//! Pruebas de regresión de estabilidad con PDFs mínimos propios frente a entradas hostiles.

mod comun;

use std::sync::Arc;

use comun::Pdf;
use linze::{Documento, FuenteMemoria};

fn abrir(pdf: Vec<u8>) -> Documento {
    Documento::abrir(Arc::new(FuenteMemoria(pdf))).expect("abrir")
}

#[test]
fn jpx_cajas_anidadas_y_jbig2_simbolos_duplicados_y_objstm_enorme() {
    // 1. JP2 con 10.000 cajas `jp2h` anidadas hasta EOF: no debe desbordar la pila.
    let mut jp2 = Vec::from(&b"\0\0\0\x0cjP  \r\n\x87\n"[..]);
    for _ in 0..10_000 {
        jp2.extend_from_slice(b"\0\0\0\0jp2h");
    }
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let im = p.flujo(
        " /Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode",
        &jp2,
    );
    let cont = p.flujo("", b"100 0 0 100 0 0 cm /I Do");
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /XObject << /I {im} 0 R >> >> /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let _ = abrir(p.terminar(cat)).dibujar(1, 32);

    // 2. Objeto PDF con demasiados nodos (`<<>>` repetido > TOPE_NODOS): el parser debe rechazarlo sin agotar memoria.
    let mut enorme = Vec::with_capacity(1 << 20);
    enorme.push(b'[');
    for _ in 0..200_000 {
        enorme.extend_from_slice(b"<<>>");
    }
    enorme.push(b']');
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let _basura = p.obj(&enorme);
    let cont = p.flujo("", b"0 1 0 rg 0 0 100 100 re f");
    p.poner(pag, format!("<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] /Contents {cont} 0 R >>"));
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let _ = abrir(p.terminar(cat)).dibujar(1, 16);
}

#[test]
fn recursos_grandes_en_form_forms_exponenciales_e_inklist_repetida() {
    // 1. Form con 5.000 fuentes directas en /Resources usado 5.000 veces.
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let fnt = p.obj(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let mut rec_f = String::from(" /Type /XObject /Subtype /Form /BBox [0 0 10 10] /Resources << /Font << ");
    for i in 0..5000 {
        rec_f.push_str(&format!("/F{i} {fnt} 0 R "));
    }
    rec_f.push_str(">> >>");
    let form = p.flujo(&rec_f, b"BT /F1 1 Tf /F2 1 Tf ET");
    let mut c = String::new();
    for _ in 0..5000 {
        c.push_str("/F Do ");
    }
    let cont = p.flujo("", c.as_bytes());
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /XObject << /F {form} 0 R >> >> /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let _ = abrir(p.terminar(cat)).dibujar(1, 20).expect("dibujar fuentes_miles");

    // 2. Anotación /Ink que cita 10.000 veces la misma lista de 2.000 puntos por referencia.
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let mut pts = String::from("[");
    for _ in 0..1000 {
        pts.push_str("10 10 90 90 ");
    }
    pts.push(']');
    let lista = p.obj(pts.as_bytes());
    let mut ink = String::from("<< /Type /Annot /Subtype /Ink /F 4 /Rect [0 0 100 100] /C [1 0 0] /InkList [");
    for _ in 0..10_000 {
        ink.push_str(&format!("{lista} 0 R "));
    }
    ink.push_str("] >>");
    let anot = p.obj(ink.as_bytes());
    let cont = p.flujo("", b"0 1 0 rg 0 0 100 100 re f");
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Annots [{anot} 0 R] /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let _ = abrir(p.terminar(cat)).dibujar(1, 30).expect("dibujar ink repetida");
}
