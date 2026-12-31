//! Pruebas de regresión de texto: /TK (knockout), texto bajo máscara suave, notdefrange y CMaps predefinidos.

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

fn pagina_con_recursos(recursos: &str, contenido: &[u8]) -> Vec<u8> {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let c = p.flujo("", contenido);
    p.poner(
        pag,
        format!("<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] /Resources << {recursos} >> /Contents {c} 0 R >>"),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    p.terminar(cat)
}

#[test]
fn tk_falso_compone_y_tk_verdadero_tapa() {
    // Dos 'I' mayúsculas translúcidas (ca=0.5) negras superpuestas en el mismo sitio con Helvetica-Bold:
    // - con /TK false, la segunda oscurece la primera (~64 sobre blanco);
    // - con /TK true, la segunda sustituye a la primera (~128 sobre blanco).
    let hacer = |tk: bool| {
        let rec = format!(
            "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >> >> \
             /ExtGState << /G << /ca 0.5 /TK {} >> >>",
            if tk { "true" } else { "false" }
        );
        let cont = b"/G gs 0 0 0 rg BT /F1 120 Tf -30 Tc 20 10 Td (II) Tj ET";
        let img = abrir(pagina_con_recursos(&rec, cont)).dibujar(1, 100).expect("dibujar");
        // Mínimo de canal gris en la página: zona donde se solapan ambas astas.
        img.rgb.as_chunks::<3>().0.iter().map(|c| c[0]).min().unwrap_or(255)
    };
    let con_tk_falso = hacer(false);
    let con_tk_cierto = hacer(true);
    assert!(con_tk_falso <= 80, "con /TK false el solape debe oscurecer (~64), dio {con_tk_falso}");
    assert!((110..=145).contains(&con_tk_cierto), "con /TK true el solape queda a alfa simple (~128), dio {con_tk_cierto}");
}

#[test]
fn tk_verdadero_tapa_letra_opaca_previa_en_mismo_bt() {
    // Primera letra opaca roja; segunda en el mismo BT..ET translúcida azul (ca=0.5) en el mismo sitio:
    // con /TK true (por defecto), la segunda debe tapar a la roja sobre el fondo blanco -> [128, 128, 255].
    let rec = "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >> >> \
               /ExtGState << /G << /ca 0.5 /TK true >> >>";
    let cont = b"BT /F1 140 Tf 1 0 0 rg 1 0 0 1 20 5 Tm (I) Tj /G gs 0 0 1 rg 1 0 0 1 20 5 Tm (I) Tj ET";
    let img = abrir(pagina_con_recursos(rec, cont)).dibujar(1, 100).expect("dibujar");
    // Buscar un píxel interior del asta (donde el azul es alto y el verde bajo).
    let muestra = img
        .rgb
        .as_chunks::<3>()
        .0
        .iter()
        .find(|c| c[2] > 230 && c[1] < 160)
        .expect("debe haber tinta del asta");
    assert!(
        muestra[0].abs_diff(128) <= 15 && muestra[1].abs_diff(128) <= 15 && muestra[2] >= 240,
        "el azul translúcido debía tapar al rojo sobre blanco (~[128,128,255]), dio {muestra:?}"
    );
}

#[test]
fn tk_verdadero_con_letra_del_reves_no_anula_vueltas() {
    // Dos 'I' translúcidas iguales superpuestas, la segunda invertida en Y (det < 0):
    // pintarlas por separado en el grupo knockout evita que sus vueltas opuestas se cancelen.
    let rec = "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >> >> \
               /ExtGState << /G << /ca 0.5 /TK true >> >>";
    let cont = b"/G gs 0 0 0 rg BT /F1 100 Tf 1 0 0 1 35 15 Tm (I) Tj 1 0 0 -1 35 87 Tm (I) Tj ET";
    let img = abrir(pagina_con_recursos(rec, cont)).dibujar(1, 100).expect("dibujar");
    // En el centro del solape tiene que haber tinta (~128), nunca un agujero blanco (255).
    let oscuros = img.rgb.as_chunks::<3>().0.iter().filter(|c| c[0] < 160).count();
    assert!(oscuros > 400, "las vueltas opuestas no deben cancelarse: solo {oscuros} píxeles con tinta");
}

#[test]
fn mascara_suave_con_texto_no_pisa_matriz_externa() {
    // Máscara suave que contiene su propio BT..ET pintando blanco en toda la página,
    // mientras el texto exterior dibuja una 'I' roja en x=60: no debe desplazarla.
    let mut p = Pdf::new();
    let cat = p.reservar();
    let paginas = p.reservar();
    let pag = p.reservar();
    let f = p.obj(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold >>");
    let form = p.flujo(
        &format!(
            " /Type /XObject /Subtype /Form /BBox [0 0 100 100] \
             /Group << /S /Transparency /I true >> \
             /Resources << /Font << /F1 {f} 0 R >> >>"
        ),
        b"1 1 1 rg 0 0 100 100 re f BT /F1 20 Tf 1 0 0 1 5 5 Tm (A) Tj ET",
    );
    let gs = p.obj(format!("<< /Type /ExtGState /SMask << /Type /Mask /S /Luminosity /G {form} 0 R >> >>"));
    let cont = p.flujo("", b"/G gs 1 0 0 rg BT /F1 100 Tf 1 0 0 1 60 10 Tm (I) Tj ET");
    p.poner(
        pag,
        format!(
            "<< /Type /Page /Parent {paginas} 0 R /MediaBox [0 0 100 100] \
             /Resources << /Font << /F1 {f} 0 R >> /ExtGState << /G {gs} 0 R >> >> \
             /Contents {cont} 0 R >>"
        ),
    );
    p.poner(paginas, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {paginas} 0 R >>"));
    let img = abrir(p.terminar(cat)).dibujar(1, 100).expect("dibujar");
    let img = &img;
    // Debe haber rojo en la mitad derecha (x >= 55) y nada en la izquierda (x < 30).
    let der = (55..95).flat_map(|x| (20..80).map(move |y| px(img, x, y))).filter(|c| c[0] > 200 && c[1] < 50).count();
    let izq = (0..30).flat_map(|x| (20..80).map(move |y| px(img, x, y))).filter(|c| c[0] > 200 && c[1] < 50).count();
    assert!(der > 200 && izq == 0, "texto exterior desplazado por la máscara: der={der}, izq={izq}");
}
