//! JPEG 2000: imágenes hechas con OpenJPEG (Pillow) a partir de una fórmula, y copias estropeadas.

use filtros::{EnMemoria, Jpx, ParametrosJpx, cabecera_jpx, leer_todo};

const EXACTA: &[u8] = include_bytes!("sin_perdida.jp2");
const APROXIMADA: &[u8] = include_bytes!("con_perdida.j2k");

fn leer(d: &[u8], reduccion: u32) -> Result<Vec<u8>, filtros::ErrorFiltro> {
    leer_todo(
        &mut Jpx::new(
            EnMemoria::new(d),
            ParametrosJpx {
                reduccion,
                ..Default::default()
            },
        ),
        1 << 24,
    )
}

fn formula(x: usize, y: usize) -> [u8; 3] {
    [(x * 3) as u8, (y * 5) as u8, ((x * x + y * y) / 16) as u8]
}

#[test]
fn sin_perdida_sale_exacta() {
    let c = cabecera_jpx(EXACTA).expect("cabecera");
    assert_eq!((c.ancho, c.alto, c.canales, c.niveles), (75, 53, 3, 3));
    let v = leer(EXACTA, 0).expect("imagen");
    assert_eq!(v.len(), 75 * 53 * 3);
    for (i, p) in v.as_chunks::<3>().0.iter().enumerate() {
        assert_eq!(*p, formula(i % 75, i / 75), "píxel {i}");
    }
}

#[test]
fn con_perdida_se_parece() {
    let v = leer(APROXIMADA, 0).expect("imagen");
    let e: f64 = v
        .as_chunks::<3>()
        .0
        .iter()
        .enumerate()
        .flat_map(|(i, p)| {
            let f = formula(i % 75, i / 75);
            (0..3)
                .map(move |k| (p[k] as f64 - f[k] as f64).powi(2))
                .collect::<Vec<_>>()
        })
        .sum();
    assert!(
        (e / v.len() as f64).sqrt() < 12.0,
        "error {}",
        (e / v.len() as f64).sqrt()
    );
}

#[test]
fn reducida_mide_lo_que_debe() {
    assert_eq!(leer(EXACTA, 1).expect("mitad").len(), 38 * 27 * 3);
    assert_eq!(leer(EXACTA, 3).expect("octava").len(), 10 * 7 * 3);
}

#[test]
fn en_paralelo_igual_que_en_secuencia() {
    let rep: filtros::Repartir = std::sync::Arc::new(|n, f| {
        std::thread::scope(|s| {
            for i in 0..n {
                s.spawn(move || f(i));
            }
        });
    });
    for d in [EXACTA, APROXIMADA] {
        for red in [0, 1] {
            let seq = leer(d, red).expect("seq");
            let par = leer_todo(
                &mut Jpx::con_reparto(
                    EnMemoria::new(d),
                    ParametrosJpx { reduccion: red, ..Default::default() },
                    Some(rep.clone()),
                ),
                1 << 24,
            )
            .expect("par");
            assert_eq!(seq, par, "reduccion {red}");
        }
    }
}

#[test]
fn estropeada_no_rompe() {
    let mut x = 7u32;
    for d in [EXACTA, APROXIMADA] {
        for n in 0..300 {
            let mut d = d.to_vec();
            for _ in 0..1 + n % 5 {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                let i = (x >> 8) as usize % if n % 2 == 0 { 200 } else { d.len() };
                d[i] = x as u8;
            }
            // Que no pida gigas por una dimensión inventada.
            if cabecera_jpx(&d).is_some_and(|c| c.ancho * c.alto < 1 << 20) {
                let _ = leer(&d, 0);
            }
            let _ = leer(&d[..n * d.len() / 300], 0);
        }
    }
}
