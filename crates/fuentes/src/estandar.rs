//! Las 14 fuentes estándar y el sustituto de las que no vienen incrustadas.
//!
//! Los programas son los de Foxit que reparte PDFium (BSD) y Liberation Sans (OFL 1.1), con sus licencias
//! en `datos/`. Tienen las métricas de Courier, Times, Helvetica, Symbol y ZapfDingbats.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use crate::{Codificacion, Programa};

/// Cómo es la fuente que se busca, según su descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Estilo {
    pub fija: bool,
    pub serifa: bool,
    pub negrita: bool,
    pub cursiva: bool,
}

/// Una de las 14, o la que más se parezca. Devuelve también la codificación propia de Symbol y ZapfDingbats.
pub fn estandar(nombre: &str, e: Estilo) -> Option<(Arc<Programa>, Option<Codificacion>)> {
    // Sin el prefijo de subconjunto, los blancos ni la coma.
    let n = nombre.split_once('+').map_or(nombre, |(a, b)| if a.len() == 6 { b } else { nombre });
    let n: String = n.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase();
    let hay = |v: &[&str]| v.iter().any(|s| n.contains(s));
    if n.contains("dingbats") {
        return Some((programa(12)?, Some(Codificacion::Dingbats)));
    }
    if n.starts_with("symbol") {
        return Some((programa(13)?, Some(Codificacion::Symbol)));
    }
    let negrita = e.negrita || hay(&["bold", "black", "heavy", "demi"]);
    let cursiva = e.cursiva || hay(&["italic", "oblique"]);
    let sans = hay(&["arial", "helvetica", "sans", "verdana", "calibri", "tahoma", "trebuchet", "gothic", "segoe"]);
    let fija = hay(&["courier", "mono", "consolas", "typewriter", "fixed"]) || (e.fija && !sans);
    let serifa =
        !sans && hay(&["times", "serif", "roman", "georgia", "garamond", "palatino", "bookman", "cambria", "minion", "century"]);
    let familia = if fija {
        0
    } else if serifa || (e.serifa && !sans) {
        4
    } else {
        8
    };
    Some((programa(familia + negrita as usize + 2 * cursiva as usize)?, None))
}

/// El carácter de un número de glifo de Arial. Los CIDs de una TrueType con `Identity` que no viene
/// incrustada son números de glifo de la original, y las de Microsoft comparten el principio del orden,
/// que es también el de Liberation Sans.
pub fn unicode_de_glifo(g: u32) -> Option<u32> {
    static T: OnceLock<HashMap<u32, u32>> = OnceLock::new();
    let t = T.get_or_init(|| {
        let p = programa(8);
        let mut m = HashMap::new();
        for u in 0x20..0xffff {
            if let Some(g) = p.as_ref().and_then(|p| p.por_unicode(u)) {
                m.entry(g).or_insert(u);
            }
        }
        m
    });
    t.get(&g).copied()
}

fn programa(i: usize) -> Option<Arc<Programa>> {
    macro_rules! datos {
        ($($f:literal),*) => { [$(include_bytes!(concat!("../datos/", $f))),*] };
    }
    static BYTES: [&[u8]; 14] = datos!(
        "FoxitFixed.pfb",
        "FoxitFixedBold.pfb",
        "FoxitFixedItalic.pfb",
        "FoxitFixedBoldItalic.pfb",
        "FoxitSerif.pfb",
        "FoxitSerifBold.pfb",
        "FoxitSerifItalic.pfb",
        "FoxitSerifBoldItalic.pfb",
        "LiberationSans-Regular.ttf",
        "LiberationSans-Bold.ttf",
        "LiberationSans-Italic.ttf",
        "LiberationSans-BoldItalic.ttf",
        "FoxitDingbats.pfb",
        "FoxitSymbol.pfb"
    );
    static T: [OnceLock<Option<Arc<Programa>>>; 14] = [const { OnceLock::new() }; 14];
    T.get(i)?.get_or_init(|| Programa::abrir(BYTES[i].to_vec()).map(Arc::new)).clone()
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn todas_abren_y_tienen_metricas() {
        for (n, letra, ancho) in [
            ("Courier", "A", 0.6),
            ("Courier-Bold", "A", 0.6),
            ("Courier-Oblique", "i", 0.6),
            ("Courier-BoldOblique", "i", 0.6),
            ("Times-Roman", "A", 0.722),
            ("Times-Bold", "A", 0.722),
            ("Times-Italic", "A", 0.611),
            ("Times-BoldItalic", "A", 0.667),
            ("Helvetica", "A", 0.667),
            ("Helvetica-Bold", "A", 0.722),
            ("ABCDEF+Helvetica-Oblique", "A", 0.667),
            ("Arial,BoldItalic", "A", 0.722),
            ("ZapfDingbats", "a1", 0.974),
            ("Symbol", "alpha", 0.631),
        ] {
            let (p, _) = estandar(n, Estilo::default()).expect(n);
            let u = crate::unicode_de(letra).and_then(|s| s.chars().next()).unwrap_or('x') as u32;
            let g = p.por_nombre(letra).or_else(|| p.por_unicode(u)).expect(n);
            assert!((p.avance(g).expect(n) - ancho).abs() < 0.002, "{n}: {:?}", p.avance(g));
            let c = p.contorno(g).caja().expect(n);
            assert!(c[3] - c[1] > 0.3 && c[3] < 1.0 && c[0] > -0.2 && c[2] < 1.2, "{n}: {c:?}");
        }
    }

    #[test]
    fn todos_los_glifos_caben() {
        for i in 0..14 {
            let p = programa(i).expect("abre");
            for g in 0..p.glifos() as u32 {
                if let Some(c) = p.contorno(g).caja() {
                    assert!(c.iter().all(|v| v.abs() < 3.0), "fuente {i}, glifo {g}: {c:?}");
                }
            }
        }
    }
}
