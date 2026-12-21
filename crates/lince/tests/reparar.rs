//! Ficheros con la xref rota y documentos cifrados.

mod comun;

use std::sync::Arc;

use comun::{Indice, Pdf};
use lince::{Documento, FuenteMemoria};

fn color(pdf: Vec<u8>) -> [u8; 3] {
    let doc = Documento::abrir(Arc::new(FuenteMemoria(pdf))).expect("abrir");
    let i = doc.dibujar(1, 10).expect("dibujar");
    assert!(i.avisos.is_empty());
    let k = 3 * (5 * i.ancho as usize + 5);
    [i.rgb[k], i.rgb[k + 1], i.rgb[k + 2]]
}

fn roja(indice: Indice) -> Vec<u8> {
    let mut p = Pdf::new();
    let (cat, raiz) = (p.reservar(), p.reservar());
    let c = p.flujo("", b"1 0 0 rg 0 0 10 10 re f");
    let hoja = p.obj(format!("<< /Type /Page /Parent {raiz} 0 R /MediaBox [0 0 10 10] /Contents {c} 0 R >>"));
    p.poner(raiz, format!("<< /Type /Pages /Kids [{hoja} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {raiz} 0 R >>"));
    let dentro = if indice == Indice::Clasica { vec![] } else { vec![cat, raiz, hoja] };
    p.terminar_con(cat, &dentro, indice)
}

fn donde(pdf: &[u8], que: &[u8]) -> usize {
    pdf.windows(que.len()).rposition(|w| w == que).expect("aguja")
}

#[test]
fn xref_que_falta_o_miente() {
    let bien = roja(Indice::Clasica);
    assert_eq!(color(bien.clone()), [255, 0, 0]);
    // Sin tabla ni trailer: la raíz se encuentra por su tipo.
    assert_eq!(color(bien[..donde(&bien, b"xref\n0")].to_vec()), [255, 0, 0]);
    // Todo desplazado: ningún objeto está donde dice la tabla.
    let mut corrido = b"basura al principio\n".to_vec();
    corrido.extend_from_slice(&bien);
    assert_eq!(color(corrido), [255, 0, 0]);
    // Solo miente la entrada del contenido (objeto 3).
    let mut una = bien.clone();
    let tabla = donde(&una, b"xref\n0");
    let fila = tabla + donde(&una[tabla..], b"0000000000 65535 f \n") + 3 * 20;
    una[fila..fila + 10].copy_from_slice(b"0000000003");
    assert_eq!(color(una), [255, 0, 0]);
}

#[test]
fn object_streams_sin_xref() {
    let bien = roja(Indice::Stream { predictor: false });
    let fin = donde(&bien, b"startxref");
    assert_eq!(color(bien[..fin].to_vec()), [255, 0, 0]);
}

#[test]
fn cifrados_con_contrasena() {
    let pdfs: [&[u8]; 4] = [
        include_bytes!("../../../pruebas/cifrado_rc4_40.pdf"),
        include_bytes!("../../../pruebas/cifrado_rc4_128.pdf"),
        include_bytes!("../../../pruebas/cifrado_aes_128.pdf"),
        include_bytes!("../../../pruebas/cifrado_aes_256.pdf"),
    ];
    for pdf in pdfs {
        let f = Arc::new(FuenteMemoria(pdf.to_vec()));
        for clave in [&b"lince"[..], b"duena"] {
            let doc = Documento::abrir_con_clave(f.clone(), clave).expect("abrir");
            assert_eq!(doc.dibujar(1, 1).expect("dibujar").rgb, [255, 0, 0]);
        }
        assert!(Documento::abrir_con_clave(f.clone(), b"otra").is_err());
        assert_eq!(Documento::abrir(f).err().expect("error").0, "el documento pide contraseña");
    }
}

/// Una anotación con apariencia: su caja se lleva al rectángulo, y las ocultas no se ven.
#[test]
fn apariencia_de_anotaciones() {
    let con = |extra: &str| {
        let mut p = Pdf::new();
        let (cat, raiz) = (p.reservar(), p.reservar());
        // Deja un recorte y un `q` abiertos: no deben afectar a la anotación.
        let c = p.flujo("", b"q 0 0 1 1 re W n");
        let ap = p.flujo(" /Subtype /Form /BBox [0 0 1 1] /Matrix [0 1 -1 0 0 0]", b"0 0 1 rg 0 0 1 1 re f");
        let hoja = p.obj(format!(
            "<< /Type /Page /Parent {raiz} 0 R /MediaBox [0 0 10 10] /Contents {c} 0 R /Annots [<< /Type /Annot \
             /Subtype /Stamp /Rect [2 2 8 8] /AP << /N << /Si {ap} 0 R >> >> {extra} >>] >>"
        ));
        p.poner(raiz, format!("<< /Type /Pages /Kids [{hoja} 0 R] /Count 1 >>"));
        p.poner(cat, format!("<< /Type /Catalog /Pages {raiz} 0 R >>"));
        color(p.terminar(cat))
    };
    assert_eq!(con("/AS /Si"), [0, 0, 255]);
    assert_eq!(con("/AS /Off"), [255; 3]);
    assert_eq!(con("/AS /Si /F 2"), [255; 3]);
}
