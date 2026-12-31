//! Lo que se pinta más fino que los píxeles de la página: grupos que funden colores y polígonos que comparten
//! lados. Se compara con la misma página dibujada mucho más grande y reducida, y con las condiciones sin cumplir.

mod comun;

use std::sync::Arc;

use comun::Pdf;
use linze::{Documento, FuenteMemoria, Opciones};

/// Un documento con una página de 90,3 × 90,3 que usa `/G` (un grupo con este contenido) y, dentro, `/H`.
fn abrir(contenido: &str, grupo: &str) -> Documento {
    let mut p = Pdf::new();
    let (cat, pags) = (p.reservar(), p.reservar());
    let marco = " /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Group << /S /Transparency /I true >>";
    let hoja = p.flujo(&format!("{marco} /Resources << >>"), b"0.9 0.5 0.2 rg 5 5 m 95 40 l 30 95 l f 0.1 0.4 0.8 rg 50 5 m 95 95 l 5 60 l f");
    // Las fusiones, solo si se usan: basta con que estén en los recursos para pintar más fino.
    let funden = if grupo.contains("/M gs") { "/M << /BM /Multiply /ca 0.8 >> /D << /BM [/Rara /Difference] >>" } else { "" };
    let estados = format!("/ExtGState << /N << /BM /Normal /ca 0.7 >> {funden} >>");
    let g = p.flujo(&format!("{marco} /Resources << {estados} /XObject << /H {hoja} 0 R >> >>"), grupo.as_bytes());
    let c = p.flujo("", contenido.as_bytes());
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 90.3 90.3] /Contents {c} 0 R /Resources << /XObject << /G {g} 0 R >> >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    Documento::abrir(Arc::new(FuenteMemoria(p.terminar(cat)))).expect("abrir")
}

const LADO: usize = 60;

fn normal(d: &Documento) -> Vec<f64> {
    let k = LADO as f64 / 90.3;
    let v = d.dibujar_ventana(1, [k, 0.0, 0.0, -k, 0.0, LADO as f64], LADO as u32, LADO as u32, &Opciones::default());
    v.expect("dibujar").0.chunks(4).flat_map(|p| [p[0] as f64, p[1] as f64, p[2] as f64]).collect()
}

fn fina(d: &Documento) -> Vec<f64> {
    d.dibujar(1, LADO as u32).expect("dibujar").rgb.iter().map(|&v| v as f64).collect()
}

/// Dibujada 16 veces más grande, y reducida.
fn verdad(d: &Documento) -> Vec<f64> {
    const K: usize = 16;
    let v = d.dibujar(1, (LADO * K) as u32).expect("dibujar").rgb;
    let mut s = vec![0.0; LADO * LADO * 3];
    for (i, &c) in v.iter().enumerate() {
        let (x, y) = (i / 3 % (LADO * K), i / 3 / (LADO * K));
        s[(y / K * LADO + x / K) * 3 + i % 3] += c as f64 / (K * K) as f64;
    }
    s
}

/// Diferencia media y máxima.
fn dif(a: &[f64], b: &[f64]) -> (f64, f64) {
    let d = a.iter().zip(b).map(|(a, b)| (a - b).abs());
    (d.clone().sum::<f64>() / a.len() as f64, d.fold(0.0, f64::max))
}

#[test]
fn fundir_los_bordes() {
    let hojas: String = (0..14)
        .map(|i| {
            let a = i as f64 * 0.8;
            let (s, c) = (0.45 * a.sin(), 0.45 * a.cos());
            let e = if i % 3 == 0 { "/D" } else { "/M" };
            format!("q {e} gs {c:.4} {s:.4} {:.4} {c:.4} {:.2} {:.2} cm /H Do Q ", -s, 30 + i % 4 * 9, 25 + i % 5 * 6)
        })
        .collect();
    let d = abrir("0.8 0.9 0.7 rg 0 0 91 91 re f q 0.9 0 0 0.9 0 0 cm /G Do Q", &hojas);
    let v = verdad(&d);
    let (n, f) = (dif(&normal(&d), &v), dif(&fina(&d), &v));
    assert!(f.0 < 0.8 && f.0 < 0.6 * n.0, "fina {f:?}, normal {n:?}");
}

/// Sin fusiones no se pinta más fino, y sale lo mismo.
#[test]
fn sin_fusion() {
    let d = abrir("q 0.9 0 0 0.9 0 0 cm /G Do Q", "/N gs q 0.6 0.2 -0.2 0.6 20 10 cm /H Do Q");
    assert!(normal(&d) == fina(&d));
}

fn tiras(ancho: f64, color: impl Fn(usize) -> String) -> String {
    let mut s = String::from("0.9063 0.4226 -0.4226 0.9063 30 -20 cm ");
    for i in 0..(100.0 / ancho) as usize {
        s += &format!("{} {:.3} 5 {ancho:.3} 80 re f ", color(i), i as f64 * ancho);
    }
    s
}

#[test]
fn tiras_sin_costuras() {
    let d = abrir(&tiras(2.5, |_| "0 0.2 0.4 rg".into()), "");
    let una = abrir("0.9063 0.4226 -0.4226 0.9063 30 -20 cm 0 0.2 0.4 rg 0 5 100 80 re f", "");
    let (n, f) = (dif(&normal(&d), &normal(&una)), dif(&fina(&d), &normal(&una)));
    // En el mismo color basta sumar las áreas disjuntas, incluso sin sobremuestreo.
    assert!(n.1 <= 1.0, "las tiras deben cubrir lo mismo que la pieza entera: {n:?}");
    assert!(f.1 <= 1.0 && f.0 < 0.05, "fina {f:?}, normal {n:?}");
    // Sin otras costuras, no se sobremuestrea de más: ambos caminos coinciden.
    assert_eq!(normal(&d), fina(&d));
}

#[test]
fn tiras_de_distinto_color_conservan_el_sobremuestreo() {
    let d = abrir(&tiras(2.5, |i| format!("0 0.2 {} rg", 0.4 + (i % 2) as f64 * 0.1)), "");
    let v = verdad(&d);
    let (n, f) = (dif(&normal(&d), &v), dif(&fina(&d), &v));
    assert!(n.1 > 50.0 && f.1 < 20.0 && f.0 < 0.3 * n.0, "fina {f:?}, normal {n:?}");
}

/// Si las tiras del mismo color comparten lados con otras de distinto color, se conserva el sobremuestreo.
#[test]
fn tiras_con_vecinas_de_otro_color_conservan_sobremuestreo() {
    let c = format!(
        "{} {}",
        tiras(5.0, |_| "0 0.2 0.4 rg".into()),
        tiras(5.0, |i| format!("0.8 {} 0.1 rg", (i % 2) as f64 * 0.3)),
    );
    let d = abrir(&c, "");
    let v = verdad(&d);
    let (n, f) = (dif(&normal(&d), &v), dif(&fina(&d), &v));
    assert!(f.0 < 0.5 * n.0, "fina {f:?}, normal {n:?}");
}

/// Un contenido de > 32 KB de tiras del mismo color que `trozos.rs` reparte en varias listas
/// debe salir idéntico bit a bit con un hilo y con varios hilos.
#[test]
fn tiras_en_varias_listas_identicas_con_uno_y_varios_hilos() {
    let mut c = String::from("0.8572 0.5150 -0.5150 0.8572 30 -20 cm 0.1 0.4 0.7 rg ");
    let n = 800usize;
    let ancho = 120.0 / n as f64;
    for i in 0..n {
        // Relleno de comentario para superar MINIMO (32 KB) y forzar varias listas en paralelo.
        let y = (i * 251 % n) as f64 * ancho;
        c += &format!("0 {y:.5} 120 {ancho:.5} re f % relleno_trozos_0123456789abcdef\n");
    }
    assert!(c.len() > 40 * 1024);
    let mut p = Pdf::new();
    let (cat, pags) = (p.reservar(), p.reservar());
    let fl = p.flujo("", c.as_bytes());
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 90.3 90.3] /Contents {fl} 0 R /Resources << >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(cat, format!("<< /Type /Catalog /Pages {pags} 0 R >>"));
    let bytes = Arc::new(FuenteMemoria(p.terminar(cat)));
    let d1 = Documento::abrir_con(bytes.clone(), Arc::new(linze::Hilos::new(1))).expect("abrir 1h");
    let d8 = Documento::abrir_con(bytes, Arc::new(linze::Hilos::new(8))).expect("abrir 8h");
    let i1 = d1.dibujar(1, 120).expect("1h");
    let i8 = d8.dibujar(1, 120).expect("8h");
    assert_eq!(i1.rgb, i8.rgb, "las tiras entre listas deben ser idénticas con 1 y 8 hilos");
}

/// Separadas no comparten lados: se pintan como siempre.
#[test]
fn tiras_separadas() {
    let c = tiras(2.5, |i| format!("{} 0.2 0.4 rg", i as f64 / 40.0)).replace(" 2.500 80 re", " 2.1 80 re");
    let d = abrir(&c, "");
    assert!(normal(&d) == fina(&d));
}

/// Con recortes y giros, lo fino es lo mismo dibujado mejor.
#[test]
fn tiras_recortadas() {
    let c = format!("q 10 10 m 80 20 l 60 80 l h W n {} Q 1 0 0 rg 5 5 10.5 10.5 re f", tiras(3.3, |i| format!("{} 0.5 0.4 rg", i as f64 / 40.0)));
    let d = abrir(&c, "");
    let v = verdad(&d);
    let (n, f) = (dif(&normal(&d), &v), dif(&fina(&d), &v));
    assert!(f.0 < 0.5 * n.0, "fina {f:?}, normal {n:?}");
}
