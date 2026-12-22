//! Lo que pide un lector: una ventana de la página, sin los campos que pone él y con capas apagadas.

mod comun;

use std::sync::Arc;

use comun::Pdf;
use lince::{Documento, FuenteMemoria, Opciones, Ref};

const CAMPO: usize = 10;
const FIRMA: usize = 40;
const CAPA: usize = 70;

/// Página de 100×100 con un campo de texto, una firma (el tipo lo hereda) y un cuadro en una capa.
/// Devuelve también el objeto de la capa.
fn documento() -> (Documento, u32) {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let pags = p.reservar();
    let capa = p.obj("<< /Type /OCG /Name (Capa) >>".to_string());
    let ap = p.flujo(" /Type /XObject /Subtype /Form /BBox [0 0 20 20]", b"1 0 0 rg 0 0 20 20 re f");
    let padre = p.obj("<< /FT /Sig /T (firma) >>".to_string());
    let campo = p.obj(format!(
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (a) /F 4 /Rect [{CAMPO} 10 {} 30] /AP << /N {ap} 0 R >> >>",
        CAMPO + 20
    ));
    let firma = p.obj(format!(
        "<< /Type /Annot /Subtype /Widget /Parent {padre} 0 R /F 4 /Rect [{FIRMA} 10 {} 30] /AP << /N {ap} 0 R >> >>",
        FIRMA + 20
    ));
    let c = p.flujo("", format!("/OC /C BDC 0 0 1 rg {CAPA} 10 20 20 re f EMC").as_bytes());
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 100 100] /Contents {c} 0 R /Annots [{campo} 0 R {firma} 0 R] \
         /Resources << /Properties << /C {capa} 0 R >> >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(
        cat,
        format!("<< /Type /Catalog /Pages {pags} 0 R /OCProperties << /OCGs [{capa} 0 R] /D << /Order [{capa} 0 R] >> >> >>"),
    );
    (Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir"), capa as u32)
}

const ENTERA: [f64; 6] = [1.0, 0.0, 0.0, -1.0, 0.0, 100.0];

fn ver(d: &Documento, o: &Opciones) -> [bool; 3] {
    let (px, _) = d.dibujar_ventana(1, ENTERA, 100, 100, o).expect("dibujar");
    [CAMPO, FIRMA, CAPA].map(|x| px[(80 * 100 + x + 10) * 4 + 1] < 128)
}

#[test]
fn campos_y_capas() {
    let (d, capa) = documento();
    assert_eq!(ver(&d, &Opciones::default()), [true, true, true]);
    // La firma no la pone el lector: se sigue dibujando.
    assert_eq!(ver(&d, &Opciones { sin_campos: true, ..Default::default() }), [false, true, true]);
    let apagadas = Some(vec![Ref { num: capa, generacion: 0 }]);
    assert_eq!(ver(&d, &Opciones { sin_campos: false, apagadas }), [true, true, false]);
    assert_eq!(ver(&d, &Opciones { sin_campos: false, apagadas: Some(vec![]) }), [true, true, true]);
}

#[test]
fn las_franjas_casan() {
    let (d, _) = documento();
    let o = Opciones::default();
    let m = [2.3, 0.0, 0.0, -2.3, 0.0, 230.0];
    let (todo, _) = d.dibujar_ventana(1, m, 230, 230, &o).expect("entera");
    let mut cosido = Vec::new();
    for (y, alto) in [(0, 100), (100, 77), (177, 53)] {
        let mut n = m;
        n[5] -= y as f64;
        cosido.extend(d.dibujar_ventana(1, n, 230, alto, &o).expect("franja").0);
    }
    assert!(todo == cosido);
}
