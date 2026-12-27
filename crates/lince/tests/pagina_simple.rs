//! Fase 1: una página simple con `re f` en RGB, de punta a punta.

mod comun;

use std::sync::Arc;

use lince::{Documento, FuenteMemoria};

fn abrir(pdf: Vec<u8>) -> Documento {
    Documento::abrir(Arc::new(FuenteMemoria(pdf))).expect("abrir")
}

fn px(img: &lince::Imagen, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * img.ancho + x) * 3) as usize;
    [img.rgb[i], img.rgb[i + 1], img.rgb[i + 2]]
}

#[test]
fn rectangulo_rojo_exacto() {
    // Página de 100×50 pt a 200 px: 2 px por punto. Rectángulo de (10,10) a (60,40) en puntos.
    let pdf = comun::una_pagina("[0 0 100 50]", "", &[b"1 0 0 rg 10 10 50 30 re f"], false);
    let doc = abrir(pdf);
    assert_eq!(doc.paginas().expect("paginas"), 1);
    assert_eq!(doc.tamano_pt(1).expect("pt"), (100.0, 50.0));
    let img = doc.dibujar(1, 200).expect("dibujar");
    assert_eq!((img.ancho, img.alto), (200, 100));
    // y de PDF hacia arriba: el rectángulo ocupa x ∈ [20,120) y filas ∈ [20,80).
    assert_eq!(px(&img, 20, 20), [255, 0, 0]);
    assert_eq!(px(&img, 119, 79), [255, 0, 0]);
    assert_eq!(px(&img, 19, 50), [255, 255, 255]);
    assert_eq!(px(&img, 120, 50), [255, 255, 255]);
    assert_eq!(px(&img, 50, 19), [255, 255, 255]);
    assert_eq!(px(&img, 50, 80), [255, 255, 255]);
    assert!(img.avisos.is_empty(), "{:?}", img.avisos);
}

#[test]
fn borde_a_medio_pixel_da_mezcla_exacta() {
    // 10×10 pt a 10 px. Rectángulo azul de x=2,5 a x=5: la columna 2 queda cubierta a medias.
    let pdf = comun::una_pagina("[0 0 10 10]", "", &[b"0 0 1 rg 2.5 0 2.5 10 re f"], false);
    let img = abrir(pdf).dibujar(1, 10).expect("dibujar");
    assert_eq!(px(&img, 2, 5), [128, 128, 255]);
    assert_eq!(px(&img, 3, 5), [0, 0, 255]);
    assert_eq!(px(&img, 5, 5), [255, 255, 255]);
}

#[test]
fn mismo_dibujo_escrito_de_otra_forma() {
    // Lo que hace la Pluma de generar.py: otro espacio de color, el rectángulo con vértices,
    // `cm` partida en dos, números escritos de otra forma, comentarios y el contenido partido
    // en dos streams comprimidos por la mitad de un elemento léxico.
    let normal = comun::una_pagina("[0 0 100 50]", "", &[b"q 1 0 0 rg 10 10 50 30 re f Q"], false);
    let a: &[u8] = b"q 1 0 0 1 4 -7 cm 1 0 0 1 +6. 17.0 cm /DeviceRGB cs 1 0 0 sc %comentario\n";
    let b: &[u8] = b"0 0 m 50 0 l 50 30 l 0 30 l f Q";
    let variado = comun::una_pagina("[0 0 100 50]", "", &[a, b], true);
    let i1 = abrir(normal).dibujar(1, 200).expect("normal");
    let i2 = abrir(variado).dibujar(1, 200).expect("variado");
    assert_eq!(i1.rgb, i2.rgb);
}

#[test]
fn giro_de_90_grados() {
    // Página 100×50 girada 90° en sentido horario: se ve de 50×100. El rectángulo en la
    // esquina inferior izquierda de la página pasa a la esquina superior izquierda.
    let pdf = comun::una_pagina("[0 0 100 50]", "/Rotate 90", &[b"0 1 0 rg 0 0 10 10 re f"], false);
    let doc = abrir(pdf);
    assert_eq!(doc.tamano_pt(1).expect("pt"), (50.0, 100.0));
    let img = doc.dibujar(1, 100).expect("dibujar");
    assert_eq!((img.ancho, img.alto), (50, 100));
    assert_eq!(px(&img, 2, 2), [0, 255, 0]);
    assert_eq!(px(&img, 2, 97), [255, 255, 255]);
    assert_eq!(px(&img, 47, 2), [255, 255, 255]);
}

#[test]
fn par_impar_y_gris_y_cmyk() {
    let pdf = comun::una_pagina(
        "[0 0 10 10]",
        "",
        &[b"0.5 g 0 0 10 10 re 2 2 6 6 re f* 0 0 0 1 k 4 4 2 2 re f"],
        false,
    );
    let img = abrir(pdf).dibujar(1, 10).expect("dibujar");
    assert_eq!(px(&img, 0, 0), [128, 128, 128]);
    assert_eq!(px(&img, 3, 3), [255, 255, 255]); // el agujero
    assert!(px(&img, 4, 4).iter().all(|&v| v < 40)); // k = 1: el negro de la imprenta, que no llega a 0
}

#[test]
fn pagina_que_no_existe() {
    let pdf = comun::una_pagina("[0 0 10 10]", "", &[b""], false);
    let doc = abrir(pdf);
    assert_eq!(doc.dibujar(2, 10).err().expect("error").0, "la página no existe");
    assert!(doc.dibujar(0, 10).is_err());
}

#[test]
fn texto_sin_fuente_e_imagen_en_linea_no_rompen() {
    let pdf = comun::una_pagina(
        "[0 0 10 10]",
        "",
        &[b"BT /F1 12 Tf (hola) Tj ET 0 0 m 10 10 l S BI /W 1 /H 1 /BPC 8 /CS /G ID \x00EI\n 1 0 0 rg 0 0 5 5 re f"],
        false,
    );
    let img = abrir(pdf).dibujar(1, 10).expect("dibujar");
    assert_eq!(px(&img, 1, 8), [255, 0, 0]);
}

#[test]
fn ficheros_rotos_dan_error_limpio() {
    for basura in [&b""[..], b"%PDF-1.7\n", b"%PDF-1.7\nstartxref\n999999\n%%EOF", b"no soy un pdf"] {
        assert!(Documento::abrir(Arc::new(FuenteMemoria(basura.to_vec()))).is_err());
    }
    // /Prev que apunta a sí misma: no se cuelga.
    let pdf = comun::una_pagina("[0 0 10 10]", "", &[b""], false);
    let buscar = |h: &[u8], a: &[u8]| h.windows(a.len()).rposition(|w| w == a).expect("aguja");
    let xref = buscar(&pdf, b"xref\n0");
    let fin = buscar(&pdf, b"/Root 1 0 R >>") + b"/Root 1 0 R".len();
    let mut pdf2 = pdf[..fin].to_vec();
    pdf2.extend_from_slice(format!(" /Prev {xref}").as_bytes());
    pdf2.extend_from_slice(&pdf[fin..]);
    let pdf = pdf2;
    assert_eq!(abrir(pdf).paginas().expect("paginas"), 1);
}

#[test]
fn arbol_de_paginas_profundo_sin_recursion() {
    // 100 000 niveles de /Pages con la MediaBox heredada desde la raíz.
    let mut p = comun::Pdf::new();
    let cat = p.reservar();
    let niveles = 100_000;
    let primero = p.reservar();
    let mut padre = primero;
    for _ in 1..niveles {
        let hijo = p.reservar();
        p.poner(padre, format!("<< /Type /Pages /Kids [{hijo} 0 R] /Count 1 >>"));
        padre = hijo;
    }
    let c = p.flujo("", b"0 0 1 rg 0 0 5 5 re f");
    let hoja = p.obj(format!("<< /Type /Page /Contents {c} 0 R >>"));
    p.poner(padre, format!("<< /Type /Pages /Kids [{hoja} 0 R] /Count 1 >>"));
    p.poner(primero, format!("<< /Type /Pages /MediaBox [0 0 5 5] /Kids [{} 0 R] /Count 1 >>", primero + 1));
    p.poner(cat, format!("<< /Type /Catalog /Pages {primero} 0 R >>"));
    let doc = abrir(p.terminar(cat));
    assert_eq!(doc.paginas().expect("paginas"), 1);
    assert_eq!(doc.tamano_pt(1).expect("pt"), (5.0, 5.0));
    assert_eq!(px(&doc.dibujar(1, 5).expect("dibujar"), 2, 2), [0, 0, 255]);
}

#[test]
fn imagen_fax_con_fin_de_bloque_pegado_a_ei() {
    // Una fila blanca (V0) y dos EOL de grupo 4, alineados a byte con siete ceros.
    for sep in ["", " "] {
        let mut contenido = b"q 8 0 0 1 0 0 cm BI /W 8 /H 1 /IM true /F /CCF /DP << /K -1 /Columns 8 >> ID ".to_vec();
        contenido.extend_from_slice(&[0x80, 0x08, 0, 0x80]);
        contenido.extend_from_slice(format!("{sep}EI Q 1 0 0 rg 0 1 8 1 re f").as_bytes());
        let pdf = comun::una_pagina("[0 0 8 2]", "", &[&contenido], false);
        let img = abrir(pdf).dibujar(1, 8).expect("dibujar");
        assert_eq!(px(&img, 4, 0), [255, 0, 0]);
        assert_eq!(px(&img, 4, 1), [255; 3]);
    }
}
