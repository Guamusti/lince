//! Interpretar el contenido a trozos y en paralelo tiene que dar los mismos bytes que en secuencia, también con lo que
//! no se sabe repartir. Con un solo hilo no se reparte nada.

mod comun;

use std::fmt::Write;
use std::sync::Arc;

use comun::Pdf;
use lince::{Documento, FuenteMemoria, Hilos};

const LADO: usize = 200;

struct Azar(u64);
impl Azar {
    fn hasta(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    fn coord(&mut self) -> f64 {
        self.hasta(200_000) as f64 / 1000.0
    }
}

fn pdf(contenidos: &[&str]) -> Vec<u8> {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let pags = p.reservar();
    let f = p.obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    let form = p.flujo(" /Type /XObject /Subtype /Form /BBox [0 0 30 30]", b"0 1 0 rg 0 0 20 10 re f");
    let patron = p.flujo(
        " /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 /BBox [0 0 8 8] /XStep 8 /YStep 8 /Resources << >>",
        b"1 0 0 rg 0 0 4 8 re f",
    );
    let c: String = contenidos.iter().map(|c| format!("{} 0 R ", p.flujo_flate(c.as_bytes()))).collect();
    let oculta = p.obj("<< /Type /OCG /Name (oculta) >>");
    let pag = p.obj(format!(
        "<< /Type /Page /Parent {pags} 0 R /MediaBox [0 0 {LADO} {LADO}] /Contents [{c}] /Resources << /Font << /F {f} 0 R >> /XObject << /X {form} 0 R >> /Pattern << /P1 {patron} 0 R >> /ExtGState << /G << /ca 0.5 /CA 0.25 /LW 3 >> >> /Properties << /O {oculta} 0 R >> >> >>"
    ));
    p.poner(pags, format!("<< /Type /Pages /Kids [{pag} 0 R] /Count 1 >>"));
    p.poner(
        cat,
        format!("<< /Type /Catalog /Pages {pags} 0 R /OCProperties << /OCGs [{oculta} 0 R] /D << /OFF [{oculta} 0 R] >> >> >>"),
    );
    p.terminar(cat)
}

/// El mismo contenido con comentarios al azar al final de muchas líneas, para que comprimido pase de 1 MB: entonces se
/// descomprime por piezas, y cada una se interpreta según sale.
fn engordar(s: &str) -> String {
    let mut z = Azar(s.len() as u64);
    let mut sal = String::with_capacity(s.len() * 3);
    let quiere = 2_600_000 / s.lines().count().max(1);
    for l in s.lines() {
        sal.push_str(l);
        // Los paths no los llevan en todas partes: tienen que poder cortarse.
        if z.hasta(3) > 0 {
            sal.push_str(" %");
            for _ in 0..(quiere * 3 / 2).div_ceil(8) {
                let _ = write!(sal, "{:08x}", z.hasta(1 << 31));
            }
        }
        sal.push('\n');
    }
    sal
}

fn iguales(que: &str, contenidos: &[&str]) -> Vec<u8> {
    let gordos: Vec<String> = contenidos.iter().map(|c| engordar(c)).collect();
    iguales_tal_cual(&format!("{que} (por piezas)"), &gordos.iter().map(|g| g.as_str()).collect::<Vec<_>>());
    iguales_tal_cual(que, contenidos)
}

fn iguales_tal_cual(que: &str, contenidos: &[&str]) -> Vec<u8> {
    let bytes = pdf(contenidos);
    let con = |hilos| {
        let d = Documento::abrir_con(Arc::new(FuenteMemoria(bytes.clone())), Arc::new(Hilos::new(hilos))).expect("abrir");
        d.dibujar(1, LADO as u32).expect("dibujar").rgb
    };
    let (uno, varios) = (con(1), con(4));
    assert!(uno.iter().any(|&v| v < 200), "{que}: no se ha pintado nada");
    let peor = uno.iter().zip(&varios).map(|(a, b)| a.abs_diff(*b)).max();
    assert_eq!(peor, Some(0), "{que}");
    uno
}

/// Dibujos sueltos de todas clases, con el estado cambiando por el camino. Más de 1 MB.
fn mezcla(semilla: u64, mut raro: impl FnMut(&mut Azar, &mut String, usize)) -> String {
    let (mut z, mut s) = (Azar(semilla), String::new());
    let mut abiertos = 0;
    for i in 0.. {
        if s.len() > 1_600_000 {
            break;
        }
        let (x, y) = (z.coord(), z.coord());
        let _ = match z.hasta(16) {
            0 => write!(s, "{:.2} {:.2} 0 rg ", x / 200.0, y / 200.0),
            1 => writeln!(s, "{:.2} G {:.1} w", x / 200.0, y / 100.0),
            2 if abiertos < 5 => {
                abiertos += 1;
                writeln!(s, "q 0.99 0.01 -0.01 0.99 {:.2} {:.2} cm", x / 100.0 - 1.0, y / 100.0 - 1.0)
            }
            3 if abiertos > 0 => {
                abiertos -= 1;
                writeln!(s, "Q")
            }
            4 => writeln!(s, "BT /F {:.1} Tf {x} {y} Td (a \\) (b) %) Tj ET", 1.0 + y / 40.0),
            5 => writeln!(s, "BT {x} {y} Td [(Hg) -200 <4142>] TJ ET % nota Q Q"),
            6 => writeln!(s, "[{:.1} 2] 1 d {} J {} j", 1.0 + x / 50.0, z.hasta(3), z.hasta(3)),
            7 => writeln!(s, "[] 0 d"),
            8 => writeln!(s, "q {x} {y} 40 30 re W n 0.5 g 0 0 200 200 re f Q"),
            9 => writeln!(s, "{x} {y} m {} {y} l {x} {} l b*", x + 9.0, y + 9.0),
            10 => writeln!(s, "{x} {y} m {} {y} {x} {} {} {} c S", x + 9.0, y + 9.0, x + 5.0, y - 4.0),
            _ => writeln!(s, "{x} {y} 1.5 {:.2} re f", y / 60.0),
        };
        raro(&mut z, &mut s, i);
    }
    s
}

#[test]
fn estado_texto_y_recortes() {
    let mut vistos = Vec::new();
    for semilla in 1..4 {
        vistos.push(iguales("mezcla", &[&mezcla(semilla, |_, _, _| {})]));
    }
    assert!(vistos[0] != vistos[1]);
}

#[test]
fn lo_que_no_se_reparte_corta_la_cadena() {
    let casos: [(&str, &str); 13] = [
        ("formulario", "q 1 0 0 1 50 50 cm /X Do Q\n"),
        ("contenido marcado", "/Span <</MCID 0>> BDC 3 3 20 20 re f EMC\n"),
        ("capa oculta", "/OC /O BDC 1 0 0 rg 0 0 200 200 re f EMC\n"),
        ("capa oculta con otro nombre", "/O#43 /O BDC 1 0 0 rg 0 0 200 200 re f EMC\n"),
        ("capa oculta sin cerrar", "/Span BMC /OC /O BDC\n"),
        ("EMC de más", "EMC EMC /OC /O BDC EMC EMC 0 1 0 rg\n"),
        ("imagen en línea", "q 20 0 0 20 9 9 cm BI /W 1 /H 1 /BPC 8 /CS /G ID \x55 EI Q\n"),
        ("Q de más", "Q Q Q Q Q Q Q Q 1 0 0 rg\n"),
        ("texto que recorta", "q BT /F 90 Tf 7 Tr 9 60 Td (Hola) Tj ET 0 0 200 200 re f Q\n"),
        ("operador desconocido", "1 2 3 patata\n"),
        ("número raro", "1-2 --3 40 40 re f 5 5 30. .5 re f\n"),
        ("paréntesis sin cerrar", "BT (f 10 10 m ( ET Q\n"),
        ("path sin pintar", "10 10 m 60 60 l 3 w 90 10 l S\n"),
    ];
    for (que, raro) in casos {
        for cuando in [300, 9000] {
            iguales(que, &[&mezcla(7, |_, s, i| if i == cuando { s.push_str(raro) })]);
        }
    }
}

/// El contenido marcado que no oculta nada sí se reparte, con sus diccionarios.
#[test]
fn contenido_marcado_por_todas_partes() {
    let s = mezcla(13, |z, s, _| match z.hasta(12) {
        0 => s.push_str("/P <</MCID 7 /A [<</B (>> EMC)>> <4142>]>> BDC\n"),
        1 => s.push_str("/Artifact BMC "),
        2 | 3 => s.push_str("EMC\n"),
        4 => s.push_str("/Punto MP /Punto <</X 1>> DP\n"),
        _ => {}
    });
    iguales("marcas", &[&s]);
    // Una capa oculta que se abre entre marcas de los primeros trozos y se cierra muchos después.
    let (a, b) = s.split_at(s[..500_000].rfind('\n').expect("línea") + 1);
    let c = b.find('\n').expect("línea") + 1;
    iguales("oculta a lo largo", &[a, "/OC /O BDC\n", &b[..c], "EMC 1 0 0 rg 9 9 50 50 re f\n", &b[c..]]);
}

#[test]
fn partido_entre_varios_contenidos() {
    let s = mezcla(11, |_, _, _| {});
    let por = |c: char, n: usize| s[n..].find(c).map_or(n, |k| n + k + 1);
    let (a, b) = (por(' ', 400_000), por('\n', 1_100_000));
    iguales("tres trozos", &[&s[..a], &s[a..b], &s[b..]]);
}

#[test]
fn reanudar_despues_de_patron_y_formulario() {
    let inicio = "q 0 0 180 180 re W n q /Pattern cs /P1 scn 10 10 40 40 re f ";
    let resto = "Q 0 0 1 rg 100 100 20 20 re f /X Do 50 50 20 20 re f Q\n";
    let cola = "0.5 g 160 160 5 5 re f\n".repeat(4_000);
    let esperado = iguales_tal_cual("patrón y formulario", &[inicio, resto, &cola]);
    // El Q cae más allá del primer lote de 16 MiB. El lector secuencial ya habrá
    // pedido al origen parte del dibujo que se va a repartir a continuación.
    let largo = format!("{inicio}%{}\n{resto}", "a".repeat(17 << 20));
    let obtenido = iguales_tal_cual("pausa tras leer del origen", &[&largo, &cola]);
    assert_eq!(obtenido, esperado);
}

/// Una tubería que se para antes de pintar nada, porque lo que le llega no hay por dónde cortarlo, no puede perder lo
/// que ha pintado la anterior.
#[test]
fn tuberia_que_no_empieza() {
    let s = mezcla(13, |_, _, _| {});
    let (a, b) = s.split_at(s[..500_000].rfind('\n').expect("línea") + 1);
    let linea = "/P BMC 0 0 1 rg 50 50 9 9 re f EMC\n";
    let gordos = [engordar(a), engordar(linea), engordar(b)];
    assert!(gordos[1].len() > 3 << 20 && gordos[1].lines().count() == 1);
    iguales_tal_cual("sin cortes", &[&gordos[0], &gordos[1], &gordos[2]]);
}

/// Los operadores pueden ir pegados al nombre que sigue: también ahí se corta. Y los recortes de una tubería siguen
/// puestos en la siguiente tal como estaban, sin volver a ponerlos encima de lo pintado.
#[test]
fn operadores_pegados_y_recortes_entre_tuberias() {
    let mut z = Azar(3);
    let mut s = String::from("q 1 0 0 rg 0 0 200 200 re f ");
    for i in 0..30_000 {
        let r = 95.0 - i as f64 * 0.002;
        let (x, y) = (100.0 - r + z.coord() * 1e-4, 100.0 - r);
        let _ = write!(s, "{x:.4} 100 m 100 {y:.4} l {:.4} 100 l 100 {:.4} l h W n/DeviceRGB cs ", 200.0 - x, 200.0 - y);
        let _ = writeln!(s, "{:.3} {:.3} 0.5 sc 0 0 200 200 re f/RelativeColorimetric ri", z.coord() / 200.0, z.coord() / 200.0);
    }
    let corte = |n: usize| s[..s.len() * n / 3].rfind('\n').expect("línea") + 1;
    let (a, b) = (corte(1), corte(2));
    iguales("pegados", &[&s[..a], &s[a..b], &s[b..], "Q 0 1 0 rg 5 5 9 9 re f"]);
}

/// Un solo path con todo dentro, que los trozos tienen que juntar.
#[test]
fn path_repartido_entre_trozos() {
    let mut z = Azar(5);
    let mut lineas = String::from("0.2 w 100 100 m\n");
    let mut rects = String::new();
    let mut sueltas = String::from("2 J 0.3 w\n");
    let mut discos = String::from("1 J 0.4 w\n");
    while lineas.len() < 1_300_000 {
        let _ = writeln!(lineas, "{} {} l", z.coord(), z.coord());
    }
    while rects.len() < 1_300_000 {
        let _ = writeln!(rects, "{} {} 0.3 0.2 re", z.coord(), z.coord());
    }
    while sueltas.len() < 1_300_000 {
        let (x, y) = (z.coord(), z.coord());
        let _ = writeln!(sueltas, "{x} {y} m {} {y} l {x} {} l h", x + 0.5, y + 0.4);
        let _ = writeln!(discos, "{x} {y} m {x} {y} l");
    }
    for fin in ["f", "f*", "S", "s", "B", "h W n 0 0 200 200 re f"] {
        iguales(fin, &[&format!("{lineas}{fin}\n 1 0 0 rg 5 5 20 20 re f")]);
        iguales(fin, &[&format!("{rects}{fin}\n 1 0 0 rg 5 5 20 20 re f")]);
        iguales(fin, &[&format!("{sueltas}{fin}\n 1 0 0 rg 5 5 20 20 re f")]);
    }
    iguales("discos", &[&format!("{discos}S")]);
    iguales("sin pintar", &[&format!("0 0 90 90 re f {lineas}")]);
}

/// Los recortes que se olvidan en los resúmenes: muchos en el mismo nivel, sin `q`.
#[test]
fn recortes_encadenados() {
    let mut s = String::new();
    let mut i = 0;
    while s.len() < 1_300_000 {
        let r = 90.0 - i as f64 * 0.001;
        let _ = write!(s, "{:.3} 100 m 100 {:.3} l {:.3} 100 l 100 {:.3} l h W n ", 100.0 - r, 100.0 + r, 100.0 + r, 100.0 - r);
        let _ = writeln!(s, "{:.3} 0 0.5 rg 0 0 200 200 re f", (i % 100) as f64 / 100.0);
        i += 1;
    }
    iguales("cebolla", &[&s]);
}

#[test]
fn ajustes_que_se_acumulan() {
    let mut s = String::from("/G gs 1 0 0 RG 0 0 1 rg\n");
    let mut z = Azar(3);
    while s.len() < 1_300_000 {
        let i = s.len();
        let (x, y) = (z.coord(), z.coord());
        let _ = writeln!(s, "{x} {y} m {} {y} l S {x} {y} 0.4 0.4 re f", x + 2.0);
        if i % 1000 < 40 {
            let _ = writeln!(s, "1 0 0 1 0.001 0 cm /G gs {:.2} 0 0 0 k", x / 200.0);
        }
    }
    iguales("gs y cm", &[&s]);
}

/// La misma pluma y los mismos anillos en coordenadas de página. Con la identidad
/// las cajas se solapan y el escáner general tiene que resolver el trazo.
#[test]
fn anillos_girados_con_y_sin_transformacion() {
    let girado = "3 4 -4 3 100 30 cm 1 w 0 0 8 8 re 10 0 8 8 re S";
    let directo = "5 w 100 30 m 124 62 l 92 86 l 68 54 l h 130 70 m 154 102 l 122 126 l 98 94 l h S";
    let a = iguales_tal_cual("anillos girados", &[girado]);
    let b = iguales_tal_cual("anillos en coordenadas de página", &[directo]);
    assert!(a.iter().zip(b).all(|(u, v)| u.abs_diff(v) <= 1));
}
