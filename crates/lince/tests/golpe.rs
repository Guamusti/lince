//! Grupos *knockout* (`/K true`): donde cubre, cada pintura sustituye a las anteriores. Se comparan con el mismo
//! dibujo hecho sin que nada se solape, recortando a mano lo que se borraría.

mod comun;

use std::fmt::Write;
use std::sync::Arc;

use comun::Pdf;
use lince::{Documento, FuenteMemoria};

/// Dibuja en una página azulada un formulario con `/Group` y este contenido.
fn pagina(grupo: &str, contenido: &str) -> Vec<u8> {
    let mut p = Pdf::new();
    let (cat, pags) = (p.reservar(), p.reservar());
    let marco = " /Type /XObject /Subtype /Form /BBox [0 0 100 100]";
    let estados = "/ExtGState << /M << /ca 0.5 >> /X << /ca 0.5 /BM /Multiply >> /U << /ca 1 /BM /Normal >> /S << /CA 0.5 >> >>";
    let mosaico = p.flujo(
        " /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 5 5] /XStep 5 /YStep 5 /Resources << >>",
        b"0 0.6 0 rg 0 0 5 5 re f 1 1 0 rg 1 1 2 2 re f",
    );
    let dentro = p.flujo(
        &format!("{marco} /Group << /S /Transparency /I true >> /Resources << {estados} >>"),
        b"/M gs 1 0 0 rg 40 40 40 40 re f 0 0 1 rg 60 40 20 40 re f",
    );
    let recursos = format!("{estados} /Pattern << /P {mosaico} 0 R >> /XObject << /D {dentro} 0 R >>");
    let form = p.flujo(&format!("{marco} {grupo} /Resources << {recursos} >>"), contenido.as_bytes());
    let c = p.flujo("", b"0.7 0.8 1 rg 0 0 100 100 re f 1 0.8 0.2 rg 0 50 100 50 re f /A Do");
    let mut kids = String::new();
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 100 100] /Contents {c} 0 R /Resources << /XObject << /A {form} 0 R >> >> >>"
    ));
    let _ = write!(kids, "{pag} 0 R");
    p.poner(pags, format!("<< /Type /Pages /Kids [{kids}] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    let bytes = p.terminar(cat);
    Documento::abrir(Arc::new(FuenteMemoria(bytes))).expect("abrir").dibujar(1, 200).expect("dibujar").rgb
}

fn iguales(que: &str, a: &[u8], b: &[u8]) {
    let peor = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max();
    assert!(a.len() == b.len() && peor <= Some(1), "{que}: diferencia {peor:?}");
}

const FUERA: &str = "0 0 100 100 re 40 40 40 40 re W* n";
const PRIMERO: &str = "0 0.5 0 rg 20 20 40 40 re f";

#[test]
fn el_trazo_translucido_sustituye_al_relleno() {
    let estilo = "/S gs 1 0 0 rg 0 0 1 RG 10 w";
    let separado = pagina("", &format!("{estilo} 25 25 50 50 re f 20 20 60 60 re S"));
    for op in ["B", "B*", "b", "b*"] {
        let junto = pagina("", &format!("{estilo} 20 20 60 60 re {op}"));
        iguales(op, &junto, &separado);
    }
}

#[test]
fn los_remates_redondos_no_borran_un_trazo_superpuesto() {
    let a = pagina("", "0 g 0 G 1 J 10 w 20 30 m 50 30 l 40 30 m 80 30 l S");
    let b = pagina("", "0 G 1 J 10 w 20 30 m 80 30 l S");
    iguales("remates", &a, &b);
}

#[test]
fn los_guiones_lejanos_conservan_la_fase() {
    let a = pagina("", "2 w [3 5] 0 d -10000000000000000 50 m 10000000000000000 50 l S");
    let b = pagina("", "2 w [3 5] 0 d -16 50 m 112 50 l S");
    iguales("fase", &a, &b);
}

/// `segundo` se pinta encima de `PRIMERO` y cubre el cuadrado de 40 a 80.
fn borra(que: &str, segundo: &str) {
    for aislado in [true, false] {
        for estado in ["/M gs", "/X gs"] {
            let g = |k| format!("/Group << /S /Transparency /I {aislado} /K {k} >>");
            let golpe = pagina(&g(true), &format!("{estado} {PRIMERO} {segundo}"));
            let a_mano = pagina(&g(false), &format!("{estado} q {FUERA} {PRIMERO} Q {segundo}"));
            let normal = pagina(&g(false), &format!("{estado} {PRIMERO} {segundo}"));
            iguales(&format!("{que}, aislado {aislado}, {estado}"), &golpe, &a_mano);
            assert!(golpe != normal, "{que}: el knockout no se nota");
        }
    }
}

#[test]
fn una_pintura() {
    borra("rectángulo", "1 0 0 rg 40 40 40 40 re f");
}

#[test]
fn un_path_cualquiera() {
    borra("path", "1 0 0 rg 40 40 m 60 40 l 80 40 l 80 80 l 60 80 l 40 80 l 40 60 l h f");
}

#[test]
fn un_grupo_dentro() {
    borra("grupo", "/D Do");
}

#[test]
fn un_mosaico() {
    borra("mosaico", "/Pattern cs /P scn 40 40 40 40 re f");
}

/// Los bordes a medias: lo de debajo se ve por la parte que no se cubre.
#[test]
fn borde_a_medias() {
    let g = "/Group << /S /Transparency /I true /K true >>";
    let v = pagina(g, "/M gs 0 0.5 0 rg 0 0 100 50 re f 1 0 0 rg 0 0 50.25 50 re f");
    let px = |x: usize| [0, 1, 2].map(|k| v[(150 * 200 + x) * 3 + k] as f32);
    let (rojo, verde, medio) = (px(90), px(110), px(100));
    for k in 0..3 {
        assert!((medio[k] - (rojo[k] + verde[k]) / 2.0).abs() <= 1.5, "{medio:?} entre {rojo:?} y {verde:?}");
    }
}

/// Un grupo opaco no se puede pintar suelto si es knockout y dentro hay algo translúcido.
#[test]
fn opaco_y_sin_aislar() {
    let g = |k| format!("/Group << /S /Transparency /K {k} >>");
    let golpe = pagina(&g(true), &format!("/M gs {PRIMERO} {PRIMERO}"));
    iguales("dos veces lo mismo", &golpe, &pagina(&g(false), &format!("/M gs {PRIMERO}")));
}
