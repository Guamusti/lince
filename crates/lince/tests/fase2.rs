//! Fase 2: xref streams, object streams, ficheros híbridos y árboles de páginas raros.

mod comun;

use std::sync::Arc;

use comun::{Indice, Pdf};
use lince::{Documento, FuenteMemoria};

fn abrir(pdf: Vec<u8>) -> Documento {
    Documento::abrir(Arc::new(FuenteMemoria(pdf))).expect("abrir")
}

/// Tres páginas de colores distintos y tamaños distintos, con la MediaBox heredada en una.
fn tres_paginas(indice: Indice) -> Vec<u8> {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let raiz = p.reservar();
    let c1 = p.flujo("", b"1 0 0 rg 0 0 10 10 re f");
    let c2 = p.flujo_flate(b"0 1 0 rg 0 0 10 10 re f");
    let c3 = p.flujo("", b"0 0 1 rg 0 0 10 10 re f");
    let p1 = p.obj(format!("<< /Type /Page /Parent {raiz} 0 R /MediaBox [0 0 10 20] /Contents {c1} 0 R >>"));
    let medio = p.reservar();
    let p2 = p.obj(format!("<< /Type /Page /Parent {medio} 0 R /Contents {c2} 0 R >>"));
    let p3 = p.obj(format!("<< /Type /Page /Parent {medio} 0 R /Rotate 90 /Contents {c3} 0 R >>"));
    p.poner(medio, format!("<< /Type /Pages /Parent {raiz} 0 R /MediaBox [0 0 30 10] /Kids [{p2} 0 R {p3} 0 R] /Count 2 >>"));
    p.poner(raiz, format!("<< /Type /Pages /Kids [{p1} 0 R {medio} 0 R] /Count 3 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {raiz} 0 R >>"));
    let comprimidos = if indice == Indice::Clasica { vec![] } else { vec![cat, raiz, p1, medio, p2, p3] };
    p.terminar_con(cat, &comprimidos, indice)
}

fn huella(doc: &Documento) -> Vec<((f64, f64), Vec<u8>)> {
    (1..=doc.paginas().expect("paginas"))
        .map(|n| (doc.tamano_pt(n).expect("pt"), doc.dibujar(n, 20).expect("dibujar").rgb))
        .collect()
}

#[test]
fn xref_stream_y_object_streams_dibujan_lo_mismo() {
    let base = huella(&abrir(tres_paginas(Indice::Clasica)));
    assert_eq!(base.len(), 3);
    assert_eq!(base[0].0, (10.0, 20.0));
    assert_eq!(base[1].0, (30.0, 10.0));
    assert_eq!(base[2].0, (10.0, 30.0)); // girada
    for indice in [Indice::Stream { predictor: false }, Indice::Stream { predictor: true }, Indice::Hibrido] {
        assert_eq!(huella(&abrir(tres_paginas(indice))), base);
    }
}

#[test]
fn count_falso_vuelve_al_camino_normal() {
    // La raíz dice 5 páginas y el nodo intermedio dice 1: bajar por /Count daría la página
    // equivocada. Las cuentas no cuadran, así que se indexa el árbol entero.
    let pdf = tres_paginas(Indice::Clasica);
    let s = String::from_utf8_lossy(&pdf).into_owned();
    assert!(s.contains("/Count 3") && s.contains("/Count 2"));
    let cambia = |pdf: &[u8], de: &[u8], a: &[u8]| {
        assert_eq!(de.len(), a.len()); // mismo largo: la xref sigue valiendo
        let i = pdf.windows(de.len()).position(|w| w == de).expect("aguja");
        let mut v = pdf.to_vec();
        v[i..i + a.len()].copy_from_slice(a);
        v
    };
    let pdf = cambia(&pdf, b"/Count 2", b"/Count 1");
    let pdf = cambia(&pdf, b"/Count 3", b"/Count 5");
    let base = huella(&abrir(tres_paginas(Indice::Clasica)));
    let doc = abrir(pdf);
    // Antes de indexar se cree el /Count de la raíz...
    assert_eq!(doc.paginas().expect("paginas"), 5);
    // ...pero las páginas salen bien, y tras indexar la cuenta es la de verdad.
    for (n, (pt, rgb)) in base.iter().enumerate() {
        assert_eq!(doc.tamano_pt(n + 1).expect("pt"), *pt);
        assert_eq!(&doc.dibujar(n + 1, 20).expect("dibujar").rgb, rgb);
    }
    assert_eq!(doc.paginas().expect("paginas"), 3);
    assert!(doc.dibujar(4, 20).is_err());
}

#[test]
fn ciclo_en_el_arbol_no_cuelga() {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let raiz = p.reservar();
    let c = p.flujo("", b"1 0 0 rg 0 0 5 5 re f");
    let hoja = p.obj(format!("<< /Type /Page /MediaBox [0 0 5 5] /Contents {c} 0 R >>"));
    // La raíz se contiene a sí misma.
    p.poner(raiz, format!("<< /Type /Pages /Kids [{hoja} 0 R {raiz} 0 R] /Count 2 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {raiz} 0 R >>"));
    let doc = abrir(p.terminar(cat));
    assert!(doc.dibujar(1, 5).is_ok());
    assert!(doc.dibujar(2, 5).is_err());
    assert_eq!(doc.paginas().expect("paginas"), 1);
}

#[test]
fn xref_stream_hostiles_dan_error_limpio() {
    // /Index que desborda y /W absurdos.
    for dic in [
        "/Type /XRef /Size 3 /W [1 4 2] /Index [18446744073709551615 2]",
        "/Type /XRef /Size 3 /W [1 4 2] /Index [4000000000 4000000000]",
        "/Type /XRef /Size 3 /W [9 9 9]",
        "/Type /XRef /Size 3 /W [0 0 0]",
        "/Type /XRef /Size 3",
    ] {
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let pos = pdf.len();
        let datos = [1u8, 0, 0, 0, 9, 0, 0];
        pdf.extend_from_slice(format!("1 0 obj\n<< {dic} /Length 7 >>\nstream\n").as_bytes());
        pdf.extend_from_slice(&datos);
        pdf.extend_from_slice(format!("\nendstream\nendobj\nstartxref\n{pos}\n%%EOF\n").as_bytes());
        // Error o documento sin páginas, pero nunca pánico ni reservas enormes.
        if let Ok(doc) = Documento::abrir(Arc::new(FuenteMemoria(pdf))) {
            assert!(doc.dibujar(1, 10).is_err());
        }
    }
}
