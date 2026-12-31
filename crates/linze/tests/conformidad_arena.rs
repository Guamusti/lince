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

#[test]
fn imagen_en_linea_con_ei_en_crudo_y_en_flate() {
    // Construye un flujo zlib válido compuesto por dos bloques almacenados (sin compresión):
    // el primero contiene " EI " (bytes 0x20, 0x45, 0x49, 0x20) y el segundo completa una imagen 4x1 RGB.
    fn zlib_almacenado(bloques: &[&[u8]]) -> Vec<u8> {
        let mut sal = vec![0x78, 0x01];
        let mut s1 = 1u32;
        let mut s2 = 0u32;
        for (i, b) in bloques.iter().enumerate() {
            let fin = u8::from(i + 1 == bloques.len());
            sal.push(fin); // BTYPE=00 (almacenado)
            let len = b.len() as u16;
            sal.extend_from_slice(&len.to_le_bytes());
            sal.extend_from_slice(&(!len).to_le_bytes());
            sal.extend_from_slice(b);
            for &byte in *b {
                s1 = (s1 + byte as u32) % 65521;
                s2 = (s2 + s1) % 65521;
            }
        }
        sal.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
        sal
    }

    // 1. Imagen RGB 4x1 sin filtro cuyos píxeles contienen literalmente " EI " seguido de verde.
    let crudo: [u8; 12] = [b' ', b'E', b'I', b' ', 0, 255, 0, 255, 0, 0, 255, 0];
    // 2. Imagen RGB 4x1 con /F /Fl cuyo primer bloque contiene " EI " y el segundo es azul puro.
    let flate = zlib_almacenado(&[b" EI \x00\x00", &[0, 0, 255, 0, 0, 255]]);

    let mut flujo = Vec::new();
    flujo.extend_from_slice(b"q 50 0 0 100 0 0 cm BI /W 4 /H 1 /CS /RGB /BPC 8 ID ");
    flujo.extend_from_slice(&crudo);
    flujo.extend_from_slice(b" EI Q q 50 0 0 100 50 0 cm BI /W 4 /H 1 /CS /RGB /BPC 8 /F /Fl ID ");
    flujo.extend_from_slice(&flate);
    flujo.extend_from_slice(b" EI Q");

    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let cont = p.flujo("", &flujo);
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));

    let img = abrir(p.terminar(cat)).dibujar(1, 80).expect("dibujar BI/EI");
    // Píxel en el 4º cuarto de la mitad izquierda (x ~ 35): [0, 255, 0]
    let izq = px(&img, 35, 40);
    assert!(izq[1] > 200 && izq[0] < 30 && izq[2] < 30, "mitad izquierda debe terminar el BI crudo: {izq:?}");
    // Píxel en el 4º cuarto de la mitad derecha (x ~ 75): [0, 0, 255]
    let der = px(&img, 75, 40);
    assert!(der[2] > 200 && der[0] < 30 && der[1] < 30, "mitad derecha debe decodificar el Flate completo: {der:?}");
}

#[test]
fn smask_prevalece_sobre_mask_y_mascara_reusa_form() {
    // 1. Imagen con /Mask (color-key que borraría todo el rojo) + /SMask opaca: debe mandar /SMask.
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let smask = p.flujo(
        " /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceGray /BitsPerComponent 8",
        &[255, 255, 255, 255],
    );
    let img_obj = p.flujo(
        &format!(
            " /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 \
             /Mask [255 255 0 0 0 0] /SMask {smask} 0 R"
        ),
        &[255, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0],
    );
    // 2. Máscara suave cuyo grupo dibuja el mismo Form que se está enmascarando.
    let form = p.flujo(
        " /Type /XObject /Subtype /Form /BBox [0 0 50 100] /Resources << >>",
        b"0 0 1 rg 0 0 50 100 re f",
    );
    let grp_m = p.flujo(
        &format!(
            " /Type /XObject /Subtype /Form /BBox [0 0 50 100] /Group << /S /Transparency >> \
             /Resources << /XObject << /F {form} 0 R >> >>"
        ),
        b"/F Do",
    );
    let cont = p.flujo(
        "",
        b"0 1 0 rg 0 0 100 100 re f \
          q 50 0 0 100 0 0 cm /I Do Q \
          q 1 0 0 1 50 0 cm /G gs /F Do Q",
    );
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /XObject << /I {img_obj} 0 R /F {form} 0 R >> \
             /ExtGState << /G << /SMask << /S /Alpha /G {grp_m} 0 R >> >> >> >> \
             /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let img = abrir(p.terminar(cat)).dibujar(1, 60).expect("dibujar mascaras");
    assert_eq!(px(&img, 15, 30), [255, 0, 0], "/SMask debe ignorar /Mask por color");
    assert_eq!(px(&img, 45, 30), [0, 0, 255], "la máscara debe poder dibujar el mismo Form enmascarado");
}

#[test]
fn grupos_pegados_subpixel_y_quinientos_grupos_anidados() {
    // 1. 25 grupos de 0.2×0.2 px dentro de cada píxel (sin doble antialiasing entre /BBox y contenido).
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let form = p.flujo(
        " /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /I true >> /Resources << >>",
        b"0 0 1 rg 0 0 100 100 re f",
    );
    // Dibujaremos a lado 50 (1 px = 2 pt); 1/5 px = 0.4 pt. Llenamos un área de 10×10 px (50×50 grupos).
    let mut c = String::from("1 1 1 rg 0 0 100 100 re f ");
    for j in 0..50 {
        for i in 0..50 {
            let x = 40.0 + i as f64 * 0.4;
            let y = 40.0 + j as f64 * 0.4;
            c.push_str(&format!("q 0.004 0 0 0.004 {x:.3} {y:.3} cm /F Do Q "));
        }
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
    let img = abrir(p.terminar(cat)).dibujar(1, 50).expect("dibujar grupos pegados");
    let col = px(&img, 25, 25);
    assert!(col[2] > 200 && col[0] < 110, "los grupos subpíxel pegados deben cubrir casi todo el píxel: {col:?}");

    // 2. 520 grupos anidados unos dentro de otros (debe terminar sin desbordar pila ni tope).
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let n = 520;
    let ids: Vec<usize> = (0..n).map(|_| p.reservar()).collect();
    for i in 0..n {
        let cuerpo = if i + 1 < n { b"/F Do".as_slice() } else { b"0 1 0 rg 0 0 100 100 re f".as_slice() };
        let rec = if i + 1 < n { format!("/XObject << /F {} 0 R >>", ids[i + 1]) } else { String::new() };
        let dic = format!(
            " /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency >> /Resources << {rec} >>"
        );
        let obj = format!("<<{dic} /Length {} >>\nstream\n", cuerpo.len());
        let mut raw = obj.into_bytes();
        raw.extend_from_slice(cuerpo);
        raw.extend_from_slice(b"\nendstream");
        p.poner(ids[i], raw);
    }
    let cont = p.flujo("", b"1 0 0 rg 0 0 100 100 re f /F Do");
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /XObject << /F {} 0 R >> >> /Contents {cont} 0 R >>",
            ids[0]
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let img = abrir(p.terminar(cat)).dibujar(1, 30).expect("dibujar 520 grupos");
    assert_eq!(px(&img, 15, 15), [0, 255, 0], "debe llegar al fondo de 520 grupos anidados");
}

#[test]
fn setenta_mil_q_y_vueltas_65536() {
    // 1. 70.000 `q` anidados + cambio de color + `Q`: debe restaurar el color original (verde).
    let mut c = String::with_capacity(70_000 * 4 + 128);
    c.push_str("1 0 0 rg 0 0 100 100 re f 0 1 0 rg ");
    for _ in 0..70_000 {
        c.push_str("q ");
    }
    c.push_str("0 0 1 rg Q 0 0 100 100 re f ");
    for _ in 0..69_999 {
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
    let img = abrir(p.terminar(cat)).dibujar(1, 20).expect("dibujar 70k q");
    assert_eq!(px(&img, 10, 10), [0, 255, 0], "70.000 q/Q deben restaurar el color");

    // 2. 65.536 rectángulos idénticos en el mismo path con regla no-nulo: no debe volver a 0 por overflow i16.
    let mut c2 = String::with_capacity(65_536 * 16 + 64);
    c2.push_str("1 0 0 rg 0 0 100 100 re f 0 0 1 rg ");
    for _ in 0..65_536 {
        c2.push_str("10 10 80 80 re ");
    }
    c2.push('f');
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let cont = p.flujo("", c2.as_bytes());
    p.poner(pag, format!("<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] /Contents {cont} 0 R >>"));
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let img = abrir(p.terminar(cat)).dibujar(1, 20).expect("dibujar 65536 vueltas");
    assert_eq!(px(&img, 10, 10), [0, 0, 255], "65.536 vueltas no-nulo deben pintar dentro");
}

#[test]
fn mosaicos_diminutos_estrecho_solapado_e_imagenes_en_tiras() {
    // 1. Mosaico de celda subpíxel relleno a medias con otro mosaico (mitad izquierda verde, derecha azul).
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let pat_q = p.flujo(
        " /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1 /Resources << >>",
        b"0 1 0 rg 0 0 0.5 1 re f 0 0 1 rg 0.5 0 0.5 1 re f",
    );
    let pat_p = p.flujo(
        &format!(
            " /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 1] /XStep 1 /YStep 1 \
             /Matrix [0.04 0 0 0.04 0 0] /Resources << /Pattern << /Q {pat_q} 0 R >> >>"
        ),
        b"/Pattern cs /Q scn 0 0 0.5 1 re f",
    );
    // 2. Mosaico estrecho en X (subpíxel) pero alto en Y (bandas de 20 pt, verde arriba, transparente abajo).
    let pat_est = p.flujo(
        " /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 1 20] /XStep 1 /YStep 20 \
         /Matrix [0.002 0 0 1 0 0] /Resources << >>",
        b"0 1 0 rg 0 10 1 10 re f",
    );
    // 3. Mosaico con imagen en la mitad solapada (BBox [0 0 20 20], XStep 10, imagen en x=[10..20]).
    let img_b = p.flujo(
        " /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        &[0, 0, 255],
    );
    let pat_img = p.flujo(
        &format!(
            " /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 20 20] /XStep 10 /YStep 20 \
             /Resources << /XObject << /I {img_b} 0 R >> >>"
        ),
        b"q 10 0 0 20 10 0 cm /I Do Q",
    );
    // 4. Tiras de imágenes subpíxel (0.25 px de alto, 2 px de ancho izq rojo / der azul) pegadas sin costuras.
    let img_tira = p.flujo(
        " /Type /XObject /Subtype /Image /Width 2 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        &[255, 0, 0, 0, 0, 255],
    );
    let mut c = String::from(
        "1 0 0 rg 0 0 100 100 re f \
         /Pattern cs /P scn 0 0 25 100 re f \
         /Pattern cs /E scn 25 0 25 100 re f \
         /Pattern cs /M scn 50 0 25 100 re f ",
    );
    // En lado 100 (1 px = 1 pt), 400 tiras de 0.25 pt cubren y=0..100 en x=75..100.
    for i in 0..400 {
        let y = i as f64 * 0.25;
        c.push_str(&format!("q 25 0 0 0.25 75 {y:.3} cm /T Do Q "));
    }
    let cont = p.flujo("", c.as_bytes());
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /Pattern << /P {pat_p} 0 R /E {pat_est} 0 R /M {pat_img} 0 R >> \
             /XObject << /T {img_tira} 0 R >> >> /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));

    let img = abrir(p.terminar(cat)).dibujar(1, 100).expect("dibujar mosaicos y tiras");
    // Franja 1 (x=12): media de rojo (fondo) y verde (50% de P sobre Q) -> ~[128, 128, 0]
    let c1 = px(&img, 12, 50);
    assert!(c1[0] > 100 && c1[1] > 100 && c1[2] < 20, "mosaico diminuto anidado debe ver solo verde, no azul: {c1:?}");
    // Franja 2 (x=37): bandas horizontales de 10 px: en y_pdf=15 (y_img=85) verde, en y_pdf=5 (y_img=95) rojo.
    assert_eq!(px(&img, 37, 85), [0, 255, 0], "mosaico estrecho debe pintar las bandas verdes");
    assert_eq!(px(&img, 37, 95), [255, 0, 0], "mosaico estrecho debe dejar los huecos rojos");
    // Franja 3 (x=62): mosaico con imagen solapada -> azul puro
    assert_eq!(px(&img, 62, 50), [0, 0, 255], "mosaico solapado con imagen debe llenar toda la celda");
    // Franja 4 (x=80 izquierda rojo, x=94 derecha azul): sin costuras (sin fondo ni mezcla)
    assert_eq!(px(&img, 80, 50), [255, 0, 0], "tiras subpíxel izquierda deben ser rojo puro");
    assert_eq!(px(&img, 94, 50), [0, 0, 255], "tiras subpíxel derecha deben ser azul puro");
}

#[test]
fn guiones_fase_desde_lejos_y_tinta_diminuta_en_motas() {
    // 1. 250 líneas con guiones [2 2] que empiezan en x=-5000 hasta +5000:
    //    solo se cuenta la longitud visible en el tope, conservando la fase exacta.
    let mut c = String::from("1 0 0 rg 0 0 100 100 re f 0 1 0 RG 1 w [2 2] 0 d ");
    for i in 0..50 {
        let y = 1.0 + i as f64 * 1.0;
        c.push_str(&format!("-5000 {y:.1} m 5000 {y:.1} l "));
    }
    c.push_str("S ");
    // 2. En la mitad superior (y=55..75, x=20..40), motas de 1/8 px (0.125 pt en lado 100 -> 1/8 px) pegadas en azul.
    c.push_str("0 0 1 rg ");
    for i in 0..80 {
        for j in 0..80 {
            let x = 20.0 + i as f64 * 0.125;
            let y = 55.0 + j as f64 * 0.125;
            c.push_str(&format!("{x:.3} {y:.3} 0.125 0.125 re f "));
        }
    }
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let cont = p.flujo("", c.as_bytes());
    p.poner(pag, format!("<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] /Contents {cont} 0 R >>"));
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let img = abrir(p.terminar(cat)).dibujar(1, 100).expect("dibujar guiones y motas");
    // En x=21 (dentro de [20..22] que es guion ON con periodo 4 desde -5000): verde puro; en x=23 (hueco OFF): rojo.
    assert_eq!(px(&img, 21, 75), [0, 255, 0], "guiones desde x=-5000 deben mantener fase ON exacta");
    assert_eq!(px(&img, 23, 75), [255, 0, 0], "guiones desde x=-5000 deben mantener fase OFF exacta");
    // En el cuadrado de motas (x=25, y_pdf=60 -> y_img=40): azul puro sin transparentar fondo rojo.
    assert_eq!(px(&img, 25, 40), [0, 0, 255], "motas disjuntas de 1/8 px deben sumar cobertura 1.0");
}

#[test]
fn mosaico_celda_lejana_con_imagen_y_recortes_girados_330() {
    // 1. Mosaico cuya /BBox abarca 12×12 pasos y pinta una imagen azul en la celda (11, 6).
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let im = p.flujo(
        " /Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        &[0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0, 255],
    );
    let pat = p.flujo(
        &format!(
            " /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 \
             /BBox [0 0 120 120] /XStep 10 /YStep 10 /Resources << /XObject << /I {im} 0 R >> >>"
        ),
        b"q 10 0 0 10 110 60 cm /I Do Q",
    );
    let cont = p.flujo("", b"1 0 0 rg 0 0 100 100 re f /Pattern cs /P scn 0 0 100 100 re f");
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /Pattern << /P {pat} 0 R >> >> /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let img = abrir(p.terminar(cat)).dibujar(1, 64).expect("dibujar celda lejana");
    assert_eq!(px(&img, 32, 32), [0, 0, 255], "la celda lejana (11,6) debe plegarse sobre toda la página");

    // 2. 320 recortes triangulares ligeramente decrecientes y girados anidados en `q ... W n`: no se debe cortar el tope.
    let mut c = String::from("1 0 0 rg 0 0 100 100 re f ");
    for i in 0..320 {
        let r = 45.0 - i as f64 * 0.05;
        let a0 = (i as f64 * 0.15).to_radians();
        let pt = |k: usize| {
            let a = a0 + k as f64 * std::f64::consts::TAU / 3.0;
            (50.0 + r * a.cos(), 50.0 + r * a.sin())
        };
        let (p0, p1, p2) = (pt(0), pt(1), pt(2));
        c.push_str(&format!("q {:.3} {:.3} m {:.3} {:.3} l {:.3} {:.3} l h W n ", p0.0, p0.1, p1.0, p1.1, p2.0, p2.1));
    }
    c.push_str("0 1 0 rg 0 0 100 100 re f ");
    for _ in 0..320 {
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
    let img = abrir(p.terminar(cat)).dibujar(1, 100).expect("dibujar 320 recortes");
    // El centro (50,50) queda dentro de los 320 triángulos (verde); la esquina (5,5) fuera (rojo).
    assert_eq!(px(&img, 50, 50), [0, 255, 0], "centro dentro de los 320 recortes");
    assert_eq!(px(&img, 5, 5), [255, 0, 0], "esquina fuera de los 320 recortes");
    // Un punto a radio ~25 (dentro del recorte 0..128 pero fuera del 320 de radio 29 -> probar r=20 en esquina):
    // En r=45..29, el círculo inscrito del triángulo de radio 29 tiene apotema 14.5: a distancia 22 (x=72, y=50) debe estar recortado (rojo)!
    assert_eq!(px(&img, 72, 50), [255, 0, 0], "punto recortado por los últimos triángulos debe seguir rojo");
}
