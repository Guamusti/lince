//! Mide una función tipo 4 escrita en un fichero: `ritmo FICHERO x0 x1 y0 y1 SALIDAS`.

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let Ok(src) = std::fs::read(&a[1]) else { return };
    let n: Vec<f64> = a[2..6].iter().filter_map(|v| v.parse().ok()).collect();
    let t = std::time::Instant::now();
    let Some(p) = funciones::Programa::new(&src, &[(n[0], n[1]), (n[2], n[3])], 3) else { return };
    println!("compilar {:?}, bucles {}: {}", t.elapsed(), p.bucles(), p.resumen());
    let ent = [(0..1000).map(|i| n[0] + (n[1] - n[0]) * i as f64 / 1000.0).collect(), vec![(n[2] + n[3]) / 2.1; 1000]];
    let mut sal = vec![vec![0.0; 1000]; 3];
    let t = std::time::Instant::now();
    (0..5).for_each(|_| p.evaluar(1000, &ent, &mut sal));
    println!("1000 puntos: {:?}", t.elapsed() / 5);
}
