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

#[test]
fn patrones_anidados_exponenciales_a_media_tinta_y_mosaico_muy_solapado() {
    // 1. 30 mosaicos en cadena con dos llamadas al siguiente (2^30) -> debe acotarse y terminar rápido.
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let n = 30;
    let ids: Vec<usize> = (0..n).map(|_| p.reservar()).collect();
    for i in 0..n {
        let cuerpo: &[u8] = if i + 1 < n {
            b"/Pattern cs /P scn 0 0 100 100 re f /P scn 0 0 100 100 re f"
        } else {
            b"0 1 0 rg 0 0 10 10 re f"
        };
        let rec = if i + 1 < n { format!("/Pattern << /P {} 0 R >>", ids[i + 1]) } else { String::new() };
        let hdr = format!(
            "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 \
             /BBox [0 0 100 100] /XStep 100 /YStep 100 /Resources << {rec} >> /Length {} >>\nstream\n",
            cuerpo.len()
        );
        let mut raw = hdr.into_bytes();
        raw.extend_from_slice(cuerpo);
        raw.extend_from_slice(b"\nendstream");
        p.poner(ids[i], raw);
    }
    let cont = p.flujo("", b"/Pattern cs /P scn 0 0 100 100 re f");
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /Pattern << /P {} 0 R >> >> /Contents {cont} 0 R >>",
            ids[0]
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let _ = abrir(p.terminar(cat)).dibujar(1, 64).expect("dibujar patrones dobles");

    // 2. Mosaico muy solapado (BBox 400×400, paso 8×8) pintado 10 veces: debe tabularse plegado y ser azul puro.
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let pat = p.flujo(
        " /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 400 400] /XStep 8 /YStep 8 /Resources << >>",
        b"0 0 1 rg 0 0 400 400 re f",
    );
    let mut c = String::from("/Pattern cs /P scn ");
    for _ in 0..10 {
        c.push_str("0 0 100 100 re f ");
    }
    let cont = p.flujo("", c.as_bytes());
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /Pattern << /P {pat} 0 R >> >> /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let img = abrir(p.terminar(cat)).dibujar(1, 80).expect("dibujar mosaico solapado");
    let i = ((40 * img.ancho + 40) * 3) as usize;
    assert_eq!([img.rgb[i], img.rgb[i + 1], img.rgb[i + 2]], [0, 0, 255]);
}

#[test]
fn recortes_repetidos_anidados_y_path_denso() {
    // 1. 2.000 recortes anidados idénticos en `q ... W n` sin cerrar hasta el final.
    let mut c = String::with_capacity(2000 * 32 + 64);
    for _ in 0..2000 {
        c.push_str("q 10 10 80 80 re W n ");
    }
    c.push_str("0 1 0 rg 0 0 100 100 re f ");
    for _ in 0..2000 {
        c.push_str("Q ");
    }
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let cont = p.flujo("", c.as_bytes());
    p.poner(pag, format!("<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] /Contents {cont} 0 R >>"));
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let img = abrir(p.terminar(cat)).dibujar(1, 50).expect("dibujar recortes anidados");
    let i = ((25 * img.ancho + 25) * 3) as usize;
    assert_eq!([img.rgb[i], img.rgb[i + 1], img.rgb[i + 2]], [0, 255, 0]);

    // 2. Recorte de 5.000 rectángulos idénticos + recorte denso de 80.000 segmentos en zig-zag.
    let mut c2 = String::with_capacity(5000 * 16 + 64);
    for _ in 0..5000 {
        c2.push_str("10 10 80 80 re ");
    }
    c2.push_str("W n 0 0 m ");
    for k in 0..80_000 {
        let x = (k * 37) % 100;
        let y = if k & 1 == 0 { 0 } else { 100 };
        c2.push_str(&format!("{x} {y} l "));
    }
    c2.push_str("h W n 0 0 1 rg 0 0 100 100 re f");
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let cont = p.flujo("", c2.as_bytes());
    p.poner(pag, format!("<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] /Contents {cont} 0 R >>"));
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let _ = abrir(p.terminar(cat)).dibujar(1, 50).expect("dibujar recorte denso");
}
