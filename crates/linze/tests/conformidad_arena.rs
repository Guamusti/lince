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

#[test]
fn espacios_por_defecto_nombre_abreviado_y_funcion_muestreada_trece_entradas() {
    // 1. /RGB en /Resources /ColorSpace no debe interpretarse como DeviceRGB abreviado.
    //    Usamos una Separation que convierte t=1 a rojo puro [1 0 0].
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let p1 = p.reservar();
    let p2 = p.reservar();
    // Espacio CalRGB con matriz que intercambia R y G: (1, 0, 0) -> (0, 1, 0) en XYZ/sRGB aprox (verde dominante).
    let cal_verde = p.obj(b"[/CalRGB << /WhitePoint [0.9505 1.0 1.089] /Matrix [0.2126 0.7152 0.0722 0.4124 0.2126 0.0193 0.0193 0.1192 0.9505] >>]");
    // Espacio personalizado llamado /RGB en recursos: Indexed que para índice 0 devuelve azul [0 0 255].
    let cs_rgb_rec = p.obj(b"[/Indexed /DeviceRGB 0 <0000FF>]");
    // Imagen RGB 1x1 con píxel (255, 0, 0): en página 1 sin DefaultRGB es roja; en página 2 con DefaultRGB es verde.
    let img_obj = p.flujo(" /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8", &[255, 0, 0]);
    let c1 = p.flujo("", b"q 100 0 0 100 0 0 cm /Im Do Q /RGB cs 0 sc 50 0 50 100 re f");
    let c2 = p.flujo("", b"100 0 0 100 0 0 cm /Im Do");
    p.poner(
        p1,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /ColorSpace << /RGB {cs_rgb_rec} 0 R >> /XObject << /Im {img_obj} 0 R >> >> \
             /Contents {c1} 0 R >>"
        ),
    );
    p.poner(
        p2,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /ColorSpace << /DefaultRGB {cal_verde} 0 R >> /XObject << /Im {img_obj} 0 R >> >> \
             /Contents {c2} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{p1} 0 R {p2} 0 R] /Count 2 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let doc = abrir(p.terminar(cat));
    let i1 = doc.dibujar(1, 40).expect("p1");
    let i2 = doc.dibujar(2, 40).expect("p2");
    assert_eq!(px(&i1, 5, 20), [255, 0, 0], "p1 izquierda: imagen roja sin DefaultRGB");
    assert_eq!(px(&i1, 35, 20), [0, 0, 255], "p1 derecha: /RGB del diccionario de recursos");
    let c_p2 = px(&i2, 20, 20);
    assert!(c_p2[1] > c_p2[0] + 40, "p2 debe aplicar /DefaultRGB sin reusar caché de p1: {c_p2:?}");

    // 2. Función muestreada tipo 0 con 13 entradas dentro de un DeviceN de 13 tintas.
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let mut datos = vec![0u8; (1usize << 13) * 3];
    let ult = ((1usize << 13) - 1) * 3;
    datos[ult + 1] = 255;
    let fn_obj = p.flujo(
        " /FunctionType 0 /Domain [0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1 0 1] \
         /Range [0 1 0 1 0 1] /Size [2 2 2 2 2 2 2 2 2 2 2 2 2] /BitsPerSample 8",
        &datos,
    );
    let cs_dn = p.obj(format!(
        "[/DeviceN [/T0 /T1 /T2 /T3 /T4 /T5 /T6 /T7 /T8 /T9 /T10 /T11 /T12] /DeviceRGB {fn_obj} 0 R]"
    ));
    let cont = p.flujo("", b"/DN cs 1 1 1 1 1 1 1 1 1 1 1 1 1 scn 0 0 100 100 re f");
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /ColorSpace << /DN {cs_dn} 0 R >> >> /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let img = abrir(p.terminar(cat)).dibujar(1, 30).expect("dibujar dn13");
    assert_eq!(px(&img, 15, 15), [0, 255, 0], "DeviceN con función muestreada de 13 entradas");
}
