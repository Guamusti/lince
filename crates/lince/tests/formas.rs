//! Un formulario guardado de una página a otra tiene que dar lo mismo que volver a interpretarlo, y no servir
//! cuando algo de lo que depende ha cambiado.

mod comun;

use std::fmt::Write;
use std::sync::Arc;

use comun::Pdf;
use lince::{Documento, FuenteMemoria};

/// Un dibujo con más de mil puntos. `extra`: con qué empieza.
fn dibujo(extra: &str) -> String {
    let mut s = format!("{extra} ");
    for i in 0..80 {
        let a = i as f64 * 0.7;
        let (x, y) = (50.0 + a.cos() * 40.0, 50.0 + a.sin() * 40.0);
        let _ = write!(s, "{x:.2} {y:.2} m {:.2} {y:.2} {x:.2} {:.2} {:.2} {:.2} c h f ", x + 20.0, y + 20.0, x - 9.0, y + 9.0);
    }
    s
}

/// Un PDF con una página por contenido y recursos, que llaman a los formularios `/A` y `/B`.
fn pdf(form: &str, dic: &str, paginas: &[(&str, &str)]) -> Vec<u8> {
    let mut p = Pdf::new();
    let (cat, pags) = (p.reservar(), p.reservar());
    let form = p.flujo(&format!(" /Type /XObject /Subtype /Form /BBox [0 0 100 100] {dic}"), form.as_bytes());
    let mut kids = String::new();
    for (c, r) in paginas {
        let c = p.flujo("", c.as_bytes());
        let pag = p.obj(format!(
            "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 100 100] /Contents {c} 0 R /Resources << /XObject << /A {form} 0 R >> {r} >> >>"
        ));
        let _ = write!(kids, "{pag} 0 R ");
    }
    p.poner(pags, format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", paginas.len()));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    p.terminar(cat)
}

/// Cada página, dibujada con el mismo documento y con uno nuevo, a dos tamaños. Devuelve cuántas son distintas.
fn iguales(que: &str, bytes: Vec<u8>) -> usize {
    let abrir = || Documento::abrir(Arc::new(FuenteMemoria(bytes.clone()))).expect("abrir");
    let d = abrir();
    let mut vistas = Vec::new();
    for lado in [150, 90, 150] {
        for n in 1..=d.paginas().expect("páginas") {
            let suelta = abrir().dibujar(n, lado).expect("dibujar").rgb;
            assert!(suelta.iter().any(|&v| v < 200), "{que}: no se ha pintado nada");
            assert!(d.dibujar(n, lado).expect("dibujar").rgb == suelta, "{que}: página {n} a {lado}");
            if lado == 90 && !vistas.contains(&suelta) {
                vistas.push(suelta);
            }
        }
    }
    vistas.len()
}

#[test]
fn el_mismo_en_todas_las_paginas() {
    let r = "/ExtGState << /G << /ca 0.5 >> /M << /BM /Multiply >> >>";
    let paginas = [("/A Do", r); 6];
    assert_eq!(iguales("solo", pdf(&dibujo("1 0 0 rg"), "", &paginas)), 1);
    let paginas = [
        ("0.9 g 0 0 100 100 re f /A Do 0 0 1 rg 20 20 30 30 re f", r),
        ("0.9 g 0 0 100 100 re f /A Do 0 1 0 rg 20 20 30 30 re f", r),
        ("0.9 g 0 0 100 100 re f q 10 10 50 50 re W n /A Do Q 0 1 0 rg 20 20 30 30 re f", r),
        ("0.9 g 0 0 100 100 re f q 50 0 m 100 50 l 50 100 l 0 50 l h W n /A Do /A Do Q", r),
        ("/A Do /A Do 0 1 0 rg 20 20 30 30 re f", r),
    ];
    for dic in ["", "/Resources << >>", "/Group << /S /Transparency >>", "/Group << /S /Transparency /I true >>"] {
        iguales(dic, pdf(&dibujo("1 0 0 rg"), dic, &paginas));
    }
}

#[test]
fn cambia_lo_que_lo_rodea() {
    let r = "/ExtGState << /G << /ca 0.5 >> /M << /BM /Multiply >> >>";
    // El formulario no pone su color: es el de la página.
    let paginas = [
        ("1 0 0 rg /A Do", r),
        ("1 0 0 rg /A Do", r),
        ("0 0 1 rg /A Do", r),
        ("0 0 1 rg /G gs /A Do", r),
        ("0.9 g 0 0 100 100 re f 0 0 1 rg /M gs /A Do", r),
        ("1 0 0 rg q 0.5 0 0 0.5 9 9 cm /A Do Q", r),
        ("1 0 0 rg q 0.8 0.6 -0.6 0.8 9 9 cm /A Do Q", r),
        ("1 0 0 rg /A Do", r),
    ];
    assert_eq!(iguales("estado", pdf(&dibujo(""), "", &paginas)), 6);
}

#[test]
fn usa_recursos_de_la_pagina() {
    let r = |a: f64| format!("/ExtGState << /G << /ca {a} >> >>");
    let (a, b, c) = (r(0.2), r(0.5), r(1.0));
    let paginas = [("/A Do", &a[..]), ("/A Do", &a), ("/A Do", &b), ("/A Do", &b), ("/A Do", &c)];
    assert_eq!(iguales("recursos", pdf(&dibujo("0 0 1 rg /G gs"), "", &paginas)), 3);
}
