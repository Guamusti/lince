//! Los glifos que caben en un píxel se pintan por su área: tiene que dar lo mismo que sus contornos.

mod comun;

use std::sync::Arc;

use comun::Pdf;
use linze::{Documento, FuenteMemoria};

fn dibujar(contenido: &str) -> Vec<u8> {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let pags = p.reservar();
    let f = p.obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let c = p.flujo("", contenido.as_bytes());
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 20 20] /Contents {c} 0 R /Resources << /Font << /F {f} 0 R >> >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    let d = Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir");
    d.dibujar(1, 20).expect("dibujar").rgb
}

/// Una rejilla de rótulos, con el `Tj` o `TJ` dado y la matriz lineal dada.
fn rejilla(tam: f64, paso: f64, lineal: &str, mostrar: &str) -> String {
    let mut s = format!("BT /F {tam} Tf\n");
    let n = (20.0 / paso) as usize;
    for i in 0..n * n {
        let (x, y) = ((i % n) as f64 * paso, (i / n) as f64 * paso);
        s += &format!("{lineal} {x:.4} {y:.4} Tm {mostrar}\n");
    }
    s + "ET"
}

/// El modo 4 rellena igual y además necesita contornos para recortar tras ET.
/// No hay pintura posterior a la que pueda afectar ese recorte.
fn compara(contenido: &str) {
    let rapida = dibujar(contenido);
    let normal = dibujar(&contenido.replacen("BT", "BT 4 Tr", 1));
    assert!(rapida.iter().any(|&v| v < 250), "no se ha pintado nada");
    let peor = rapida.iter().zip(&normal).map(|(a, b)| a.abs_diff(*b)).max();
    assert!(peor <= Some(2), "{contenido:.60}: {peor:?}");
}

#[test]
fn texto_girado_bajo_recorte_oblicuo() {
    let texto = rejilla(0.08, 0.32, "0.94 0.342 -0.342 0.94", "(Abc 21) Tj");
    let contenido = format!("1 1 m 19 3 l 7 18 l h W n {texto}");
    compara(&contenido);
    let img = dibujar(&contenido);
    assert_eq!(&img[..3], &[255; 3]);
    assert_ne!(img, dibujar(&texto));
}

#[test]
fn mismas_areas_que_los_contornos() {
    compara(&rejilla(0.2, 0.25, "1 0 0 1", "(8) Tj"));
    compara(&rejilla(0.06, 0.21, "1 0 0 1", "(Manzana 42) Tj"));
    compara(&rejilla(0.3, 0.4, "0 1 -1 0", "(ab) Tj"));
    // Letras de casi un píxel: unas caben y otras no.
    compara(&rejilla(1.1, 1.3, "1 0 0 1", "(Hg) Tj"));
}

#[test]
fn letras_montadas_no_se_pintan_dos_veces() {
    compara(&rejilla(0.2, 0.25, "1 0 0 1", "[(8) 556 (8) 556 (8)] TJ"));
    compara(&rejilla(0.2, 0.25, "1 0 0 1", "[(M) 300 (O)] TJ"));
    // Girado 30 grados, las cajas se montan aunque las letras no.
    compara(&rejilla(0.2, 0.4, "0.866 0.5 -0.5 0.866", "(ala) Tj"));
}

#[test]
fn glifos_cacheados_en_varias_bandas_igual_que_contornos() {
    // Página de 160×160 (10 bandas de 16 filas): compara glifos estampados (alfa 1) contra contornos (alfa 0.9999).
    let mut p_rap = Pdf::new();
    let mut p_ref = Pdf::new();
    let mut txt = String::from("BT /F 12 Tf\n");
    for row in 0..8 {
        let y = 10.0 + row as f64 * 18.0;
        txt += &format!("1 0 0 1 8.3 {y:.2} Tm (Hola mundo 0123456789) Tj\n");
    }
    txt += "ET";
    let hacer = |p: &mut Pdf, extra_gs: &str, prefijo: &str| -> Vec<u8> {
        let cat = p.reservar();
        let pags = p.reservar();
        let f = p.obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
        let gs = p.obj(extra_gs);
        let c = p.flujo("", format!("{prefijo}\n{txt}").as_bytes());
        let pag = p.obj(format!(
            "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 160 160] /Contents {c} 0 R /Resources << /Font << /F {f} 0 R >> /ExtGState << /G {gs} 0 R >> >> >>"
        ));
        p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
        p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
        let d = Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir");
        d.dibujar(1, 160).expect("dibujar").rgb
    };
    let rap = hacer(&mut p_rap, "<< /ca 1.0 >>", "/G gs");
    let ref_img = hacer(&mut p_ref, "<< /ca 0.999 >>", "/G gs");
    // Comprobar que hay texto en la parte baja de la página (bandas > 0).
    let oscuros_bajo = rap[160 * 80 * 3..].iter().filter(|&&v| v < 200).count();
    assert!(oscuros_bajo > 200, "faltan glifos en bandas inferiores: {oscuros_bajo}");
    let media: f64 = rap.iter().zip(&ref_img).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / rap.len() as f64;
    assert!(media < 5.0, "diferencia media demasiado alta: {media:.3}");
    // En posiciones exactas de medio píxel, la cobertura cuantizada a 8 bits coincide casi al píxel.
    let mut p_ex1 = Pdf::new();
    let mut p_ex2 = Pdf::new();
    let mut exacto = String::from("BT /F 16 Tf\n");
    for row in 0..8 {
        let y = 10.50 + row as f64 * 18.5;
        exacto += &format!("1 0 0 1 8.50 {y:.2} Tm (H) Tj\n");
    }
    exacto += "ET";
    let hacer_ex = |p: &mut Pdf, extra_gs: &str| -> Vec<u8> {
        let cat = p.reservar();
        let pags = p.reservar();
        let f = p.obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
        let gs = p.obj(extra_gs);
        let c = p.flujo("", format!("/G gs\n{exacto}").as_bytes());
        let pag = p.obj(format!(
            "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 160 160] /Contents {c} 0 R /Resources << /Font << /F {f} 0 R >> /ExtGState << /G {gs} 0 R >> >> >>"
        ));
        p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
        p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
        let d = Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir");
        d.dibujar(1, 160).expect("dibujar").rgb
    };
    let ex_rap = hacer_ex(&mut p_ex1, "<< /ca 1.0 >>");
    let ex_ref = hacer_ex(&mut p_ex2, "<< /ca 0.999 >>");
    let media_ex: f64 = ex_rap.iter().zip(&ex_ref).map(|(a, b)| a.abs_diff(*b) as f64).sum::<f64>() / ex_rap.len() as f64;
    assert!(media_ex < 0.15, "diferencia en rejilla 1/4 px demasiado alta: {media_ex:.4}");
}

#[test]
fn las_mascaras_compartidas_dan_los_mismos_bytes_con_uno_o_varios_hilos() {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let pags = p.reservar();
    let f = p.obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    // Una misma letra cruza varias bandas y se repite en distintas fases subpíxel.
    // La última letra supera el tamaño de la caché y debe seguir por contornos.
    let mut texto = String::from("BT /F 39 Tf ");
    for i in 0..10 {
        let x = 1.0 + (i % 4) as f64 * 0.25;
        let y = 16.0 + i as f64 * 40.5;
        texto += &format!("1 0 0 1 {x} {y} Tm (BO8gq@% Afiy) Tj ");
    }
    texto += "/F 202 Tf 1 0 0 1 305 90 Tm (H) Tj ET";
    let c = p.flujo("", texto.as_bytes());
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 480 420] /Contents {c} 0 R /Resources << /Font << /F {f} 0 R >> >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    let pdf = Arc::new(FuenteMemoria(p.terminar(cat)));
    let sec = Documento::abrir_con(pdf.clone(), Arc::new(linze::Secuencial)).expect("secuencial");
    let par = Documento::abrir_con(pdf, Arc::new(linze::Hilos::new(4))).expect("paralelo");
    let esperado = sec.dibujar(1, 480).expect("dibujar").rgb;
    assert!(esperado.iter().filter(|&&c| c < 128).count() > 10_000);
    for _ in 0..3 {
        let pag = par.dibujar(1, 480).expect("dibujar en paralelo");
        assert!(pag.rgb == esperado);
        par.reciclar(pag.rgb);
    }
}
