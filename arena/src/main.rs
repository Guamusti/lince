//! Adaptador para pdf-arena. Protocolo exacto de `medir/adaptadores/comun.h`:
//!
//! ```text
//! linze-arena FICHERO.pdf LADO_PX PREFIJO PAGINA [PAGINA...]
//! ```
//!
//! Abre el PDF una vez y escribe cada página en `PREFIJO_pN.ppm` (P6). Por stdout, una línea
//! JSON por paso, con flush en cuanto termina; escribir el PPM queda fuera de la medición. Sale
//! con código distinto de 0 si alguna página falla.

mod fichero;

use std::io::{BufWriter, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use fichero::FuenteFichero;

/// Escribe `s` como cadena JSON, con comillas.
fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn linea(s: &str) {
    let mut out = std::io::stdout().lock();
    // Si stdout se cierra (el orquestador cortó), no hay a quién contarlo.
    let _ = writeln!(out, "{s}");
    let _ = out.flush();
}

fn error(paso: &str, n: Option<usize>, msg: &str) {
    match n {
        Some(n) => linea(&format!("{{\"paso\":\"{paso}\",\"n\":{n},\"error\":{}}}", json_str(msg))),
        None => linea(&format!("{{\"paso\":\"{paso}\",\"error\":{}}}", json_str(msg))),
    }
}

fn mensaje_panico(e: Box<dyn std::any::Any + Send>) -> String {
    let m = e
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| e.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "pánico".into());
    format!("error interno: {m}")
}

fn escribir_ppm(ruta: &str, img: &linze::Imagen) -> std::io::Result<()> {
    let mut f = BufWriter::with_capacity(1 << 20, std::fs::File::create(ruta)?);
    write!(f, "P6\n{} {}\n255\n", img.ancho, img.alto)?;
    f.write_all(&img.rgb)?;
    f.flush()
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 5 {
        eprintln!("uso: {} FICHERO.pdf LADO_PX PREFIJO PAGINA [PAGINA...]", args.first().map_or("linze-arena", |s| s));
        return ExitCode::from(2);
    }
    let (ruta, prefijo) = (&args[1], &args[3]);
    let Ok(lado) = args[2].parse::<u32>() else {
        eprintln!("LADO_PX no es un número: {}", args[2]);
        return ExitCode::from(2);
    };
    linea(&format!(
        "{{\"paso\":\"motor\",\"nombre\":{},\"version\":{}}}",
        json_str(linze::NOMBRE),
        json_str(linze::VERSION)
    ));

    let t = Instant::now();
    let abierto = catch_unwind(|| -> linze::Resultado<(linze::Documento, usize)> {
        let fuente: Arc<dyn linze::Fuente> = Arc::new(FuenteFichero::abrir(ruta)?);
        // LINZE_HILOS=n fija los hilos (para medir); por defecto, todos los núcleos.
        // Se sigue aceptando el nombre anterior LINCE_HILOS por compatibilidad.
        let hilos_env = std::env::var("LINZE_HILOS").or_else(|_| std::env::var("LINCE_HILOS")).ok();
        let ejecutor: Arc<dyn linze::Ejecutor> = match hilos_env.and_then(|v| v.parse().ok()) {
            Some(n) => Arc::new(linze::Hilos::new(n)),
            None => linze::ejecutor_por_defecto(),
        };
        let doc = linze::Documento::abrir_con(fuente, ejecutor)?;
        let n = doc.paginas()?;
        Ok((doc, n))
    });
    let doc = match abierto {
        Ok(Ok((doc, n))) => {
            linea(&format!("{{\"paso\":\"abrir\",\"s\":{:.6},\"paginas\":{n}}}", t.elapsed().as_secs_f64()));
            doc
        }
        Ok(Err(e)) => {
            error("abrir", None, &e.0);
            return ExitCode::from(1);
        }
        Err(p) => {
            error("abrir", None, &mensaje_panico(p));
            return ExitCode::from(1);
        }
    };

    let fallos = doc.con_equipo(|| {
        let mut fallos = false;
        for a in &args[4..] {
            let n: usize = match a.parse() {
                Ok(n) if n >= 1 => n,
                _ => {
                    error("pagina", None, &format!("número de página no válido: {a}"));
                    fallos = true;
                    continue;
                }
            };
            let t = Instant::now();
            let r = catch_unwind(AssertUnwindSafe(|| -> linze::Resultado<(linze::Imagen, (f64, f64))> {
                let pt = doc.tamano_pt(n)?;
                Ok((doc.dibujar(n, lado)?, pt))
            }));
            let s = t.elapsed().as_secs_f64();
            match r {
                Ok(Ok((img, (wpt, hpt)))) => {
                    linea(&format!(
                        "{{\"paso\":\"pagina\",\"n\":{n},\"s\":{s:.6},\"pt\":[{wpt:.3},{hpt:.3}],\"px\":[{},{}]}}",
                        img.ancho, img.alto
                    ));
                    if !img.avisos.is_empty() {
                        eprintln!("página {n}: sin dibujar todavía: {}", img.avisos.iter().copied().collect::<Vec<_>>().join(", "));
                    }
                    let ppm = format!("{prefijo}_p{n}.ppm");
                    if let Err(e) = escribir_ppm(&ppm, &img) {
                        eprintln!("no se pudo escribir {ppm}: {e}");
                        fallos = true;
                    }
                    doc.reciclar(img.rgb);
                }
                Ok(Err(e)) => {
                    error("pagina", Some(n), &e.0);
                    fallos = true;
                }
                Err(p) => {
                    error("pagina", Some(n), &mensaje_panico(p));
                    fallos = true;
                }
            }
        }
        fallos
    });
    if fallos { ExitCode::from(1) } else { ExitCode::SUCCESS }
}
