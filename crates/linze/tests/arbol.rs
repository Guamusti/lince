//! Fase 2: el escaneo paralelo del árbol de páginas da lo mismo que el camino normal, también
//! cuando no se cumplen las condiciones de sus rutas rápidas.

mod comun;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use comun::{Indice, Pdf};
use sintaxis::{Documento, Ejecutor, FuenteMemoria, Secuencial, Topes};

/// Un ejecutor con hilos de verdad, para el test.
struct Cuatro;

impl Ejecutor for Cuatro {
    fn hilos(&self) -> usize {
        4
    }
    fn para_cada(&self, n: usize, f: &(dyn Fn(usize) + Sync)) {
        let sig = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    loop {
                        let i = sig.fetch_add(1, Ordering::Relaxed);
                        if i >= n {
                            break;
                        }
                        f(i);
                    }
                });
            }
        });
    }
}

/// Cadena de `n` nodos como la de infinito: el nodo k tiene /Kids [página k, nodo k+1]. Con
/// MediaBox y Rotate heredados de lejos y números de objeto barajados.
#[derive(Default)]
struct Opciones {
    n: usize,
    /// Nodo con un /Count falso.
    count_falso: Option<usize>,
    /// Página sin /Type (no es candidata del escaneo).
    hoja_sin_tipo: Option<usize>,
    /// Nodo con la clave Kids escrita con un escape: el prefiltro no la ve.
    kids_escapado: Option<usize>,
    /// Nodo cuya página es también la de otro.
    repetida: Option<usize>,
    /// Nodo que apunta a uno de más arriba en vez de al siguiente.
    ciclo: Option<usize>,
    /// Con el nodo siguiente a veces delante de la página, y a veces con más páginas por medio.
    desorden: bool,
    /// Uno de cada tantos objetos va suelto por el fichero.
    sueltos: Option<usize>,
}

fn cadena(o: &Opciones) -> Vec<u8> {
    let mut p = Pdf::new();
    let cat = p.reservar();
    let mut nodos = Vec::new();
    let mut paginas = Vec::new();
    // Números barajados: reservas intercaladas en un orden que no es el del árbol.
    for k in 0..o.n {
        if k % 3 == 0 {
            paginas.push(p.reservar());
            nodos.push(p.reservar());
        } else {
            nodos.push(p.reservar());
            paginas.push(p.reservar());
        }
    }
    let contenido = p.flujo("", b"0 0 1 rg 0 0 5 5 re f");
    let mut extras = Vec::new();
    let tam = ["[0 0 30 30]", "[0 0 595 842]", "[0 0 842 595]", "[0 0 200 200]"];
    for k in 0..o.n {
        let pagina = if o.repetida == Some(k) { paginas[k / 2] } else { paginas[k] };
        let sigue = if o.ciclo == Some(k) { nodos.get(k / 2) } else { nodos.get(k + 1) };
        let mut hijos = vec![pagina];
        if let Some(&s) = sigue {
            let antes = o.desorden && k % 3 == 1;
            hijos.insert(if antes { 0 } else { 1 }, s);
        }
        let mut cuenta = o.n - k;
        if o.desorden {
            // Cada siete nodos, tres páginas más: una delante y dos detrás.
            cuenta += 3 * (o.n.div_ceil(7) - k.div_ceil(7));
            if k % 7 == 0 {
                let mas: Vec<usize> = (0..3).map(|i| p.obj(format!("<< /Type /Page /MediaBox [0 0 {} 9] >>", 50 + k + i))).collect();
                hijos.insert(0, mas[0]);
                hijos.extend(&mas[1..]);
                extras.extend(mas);
            }
        }
        let kids = format!("[{}]", hijos.iter().map(|h| format!("{h} 0 R ")).collect::<String>());
        if o.count_falso == Some(k) {
            cuenta += 7;
        }
        let mut extra = String::new();
        if k % 37 == 0 {
            extra += &format!(" /MediaBox {}", tam[(k / 37) % tam.len()]);
        }
        if k % 53 == 0 {
            extra += &format!(" /Rotate {}", (k / 53 % 4) * 90);
        }
        let clave_kids = if o.kids_escapado == Some(k) { "/K#69ds" } else { "/Kids" };
        p.poner(nodos[k], format!("<< /Type /Pages {clave_kids} {kids} /Count {cuenta}{extra} >>"));
        let tipo = if o.hoja_sin_tipo == Some(k) { "" } else { "/Type /Page " };
        let propia = if k % 11 == 0 { " /MediaBox [0 0 10 20]" } else { "" };
        p.poner(paginas[k], format!("<< {tipo}/Contents {contenido} 0 R{propia} >>"));
    }
    p.poner(cat, format!("<< /Type /Catalog /Pages {} 0 R >>", nodos[0]));
    let mut comprimidos: Vec<usize> = nodos.iter().chain(&paginas).chain(&extras).copied().collect();
    comprimidos.push(cat);
    if let Some(cada) = o.sueltos {
        comprimidos.retain(|c| !c.is_multiple_of(cada));
    }
    if comprimidos.is_empty() {
        return p.terminar(cat);
    }
    p.terminar_con(cat, &comprimidos, Indice::Stream { predictor: true })
}

fn abrir(pdf: &[u8], paralelo: bool) -> Documento {
    let doc = Documento::abrir(Arc::new(FuenteMemoria(pdf.to_vec()))).expect("abrir");
    if paralelo {
        doc.con_ejecutor(Arc::new(Cuatro)).con_topes(Topes { escaneo_desde: 0, ..Topes::default() })
    } else {
        doc.con_ejecutor(Arc::new(Secuencial))
    }
}

/// Tamaño de cada página pedida por separado (camino rápido, documento recién abierto), y
/// también todas de una vez con el índice completo (camino normal).
type Tamanos = (Vec<Option<(f64, f64)>>, Vec<(f64, f64)>);

fn tamanos(pdf: &[u8], paralelo: bool, paginas: &[usize]) -> Tamanos {
    let sueltas = paginas.iter().map(|&i| abrir(pdf, paralelo).pagina(i).ok().map(|p| p.tamano_pt())).collect();
    let doc = abrir(pdf, paralelo);
    let todas = doc.paginas().expect("paginas").iter().map(|p| p.tamano_pt()).collect();
    (sueltas, todas)
}

fn comprobar(o: Opciones) {
    let pdf = cadena(&o);
    // Páginas cerca (camino rápido sin escaneo) y lejos (más allá del tope de niveles).
    let pedir: Vec<usize> = [0, 1, 2, 31, 32, 33, 100, o.n / 2, o.n - 2, o.n - 1, o.n, o.n + 5].into();
    let normal = tamanos(&pdf, false, &pedir);
    let paralelo = tamanos(&pdf, true, &pedir);
    assert_eq!(normal, paralelo);
    // Y lo que dice el índice completo es lo que devuelve cada búsqueda suelta.
    for (k, &i) in pedir.iter().enumerate() {
        assert_eq!(normal.0[k], normal.1.get(i).copied(), "página {i}");
    }
}

#[test]
fn escaneo_en_serie_con_herencia_y_cuenta_incorrecta() {
    for count_falso in [None, Some(400)] {
        let pdf = cadena(&Opciones { n: 1200, count_falso, desorden: true, ..Default::default() });
        let normal = abrir(&pdf, false);
        let serie = abrir(&pdf, false).con_topes(Topes { escaneo_desde: 0, ..Topes::default() });
        for i in [1100, 800, 42] {
            assert_eq!(serie.pagina(i).expect("página en serie").tamano_pt(), normal.paginas().expect("páginas")[i].tamano_pt());
        }
    }
}

#[test]
fn cadena_limpia() {
    comprobar(Opciones { n: 1200, ..Default::default() });
}

#[test]
fn count_falso_a_media_cadena() {
    comprobar(Opciones { n: 1200, count_falso: Some(400), ..Default::default() });
    comprobar(Opciones { n: 1200, count_falso: Some(1100), desorden: true, ..Default::default() });
}

#[test]
fn hoja_sin_tipo() {
    comprobar(Opciones { n: 1200, hoja_sin_tipo: Some(700), ..Default::default() });
}

#[test]
fn kids_con_escape() {
    comprobar(Opciones { n: 1200, kids_escapado: Some(300), ..Default::default() });
}

#[test]
fn paginas_antes_y_despues_del_nodo() {
    comprobar(Opciones { n: 1200, desorden: true, ..Default::default() });
}

#[test]
fn pagina_repetida_y_ciclo() {
    comprobar(Opciones { n: 1200, repetida: Some(900), ..Default::default() });
    comprobar(Opciones { n: 1200, ciclo: Some(900), ..Default::default() });
    comprobar(Opciones { n: 1200, ciclo: Some(20), desorden: true, ..Default::default() });
}

/// Algunos objetos, o todos, no están en object streams: el primer escaneo no los ve.
#[test]
fn objetos_sueltos() {
    for cada in [1, 2, 3, 50, 1000] {
        comprobar(Opciones { n: 1200, sueltos: Some(cada), desorden: cada == 3, ..Default::default() });
    }
}
