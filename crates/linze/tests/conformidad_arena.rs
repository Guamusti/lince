//! Pruebas de regresión de conformidad con PDFs mínimos propios (capas, color, imágenes, topes, mosaicos y trazos).

mod comun;

use std::sync::Arc;

use comun::Pdf;
use linze::{Documento, FuenteMemoria};

fn abrir(pdf: Vec<u8>) -> Documento {
    Documento::abrir(Arc::new(FuenteMemoria(pdf))).expect("abrir")
}

fn px(img: &linze::Imagen, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * img.ancho + x) * 3) as usize;
    [img.rgb[i], img.rgb[i + 1], img.rgb[i + 2]]
}

#[test]
fn ocmd_con_ve_y_diccionario_directo_y_apariencia_oculta() {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let ocg_on = p.obj(b"<< /Type /OCG /Name (Encendida) >>");
    let ocg_off = p.obj(b"<< /Type /OCG /Name (Apagada) >>");
    // OCMD con /VE que contradice /P (/P dice AnyOn, pero /VE dice [/Not ocg_on] -> oculta).
    let ocmd_ve = p.obj(format!("<< /Type /OCMD /OCGs [{ocg_on} 0 R] /P /AnyOn /VE [/Not {ocg_on} 0 R] >>"));
    // Apariencia de anotación pintada en rojo pero marcada con /OC apagada.
    let ap_oculta = p.flujo(
        &format!(" /Type /XObject /Subtype /Form /BBox [0 0 100 100] /OC {ocg_off} 0 R"),
        b"1 0 0 rg 0 0 100 100 re f",
    );
    let anot = p.obj(format!(
        "<< /Type /Annot /Subtype /Stamp /Rect [0 0 100 100] /AP << /N {ap_oculta} 0 R >> >>"
    ));
    // OCMD escrito directamente en /Properties sin /Type /OCMD, con /P /AllOff sobre ocg_on -> oculto.
    let cont = p.flujo(
        "",
        b"0 1 0 rg 0 0 100 100 re f \
          /OC /M1 BDC 1 0 0 rg 0 0 100 100 re f EMC \
          /OC /M2 BDC 0 0 1 rg 0 0 100 100 re f EMC",
    );
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /Properties << /M1 {ocmd_ve} 0 R /M2 << /OCGs [{ocg_on} 0 R] /P /AllOff >> >> >> \
             /Annots [{anot} 0 R] /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(
        cat,
        format!(
            "<< /Type /Catalog /Pages {paginas} 0 R \
             /OCProperties << /OCGs [{ocg_on} 0 R {ocg_off} 0 R] /D << /BaseState /ON /OFF [{ocg_off} 0 R] >> >> >>"
        ),
    );
    let img = abrir(p.terminar(cat)).dibujar(1, 50).expect("dibujar");
    assert_eq!(px(&img, 25, 25), [0, 255, 0], "debe verse solo el fondo verde");
}
