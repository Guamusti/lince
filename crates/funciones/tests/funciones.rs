//! Las funciones, por sus valores; y el tipo 4 compilado, contra el intérprete, bit a bit.

use funciones::{Clase, Funcion, Muestras, Programa};

const UNO: (f64, f64) = (0.0, 1.0);

fn azar(s: &mut u64) -> f64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    (*s >> 11) as f64 / (1u64 << 53) as f64
}

/// Compara los dos caminos en puntos al azar del dominio. Devuelve cuántos bucles se han encontrado.
fn igual(src: &str, dominio: &[(f64, f64)], salidas: usize, puntos: usize) -> usize {
    let c = Programa::new(src.as_bytes(), dominio, salidas).expect("compila");
    let i = Programa::sin_compilar(src.as_bytes(), salidas).expect("se lee");
    let mut s = 0x1234_5678_9abc_def1;
    let ent: Vec<Vec<f64>> =
        dominio.iter().map(|&(a, b)| (0..puntos).map(|_| a + azar(&mut s) * (b - a)).collect()).collect();
    let (mut x, mut y) = (vec![vec![0.0; puntos]; salidas], vec![vec![0.0; puntos]; salidas]);
    c.evaluar(puntos, &ent, &mut x);
    i.evaluar(puntos, &ent, &mut y);
    for k in 0..salidas {
        for p in 0..puntos {
            let (a, b) = (x[k][p], y[k][p]);
            assert!(a == b || (a.is_nan() && b.is_nan()), "salida {k}, punto {p}: {a} y no {b}");
        }
    }
    c.bucles()
}

#[test]
fn exponencial_y_tramos() {
    let exp = |c0: f64, c1: f64, n: f64| Funcion {
        dominio: vec![UNO],
        rango: vec![],
        clase: Clase::Exponencial { c0: vec![c0], c1: vec![c1], n },
    };
    assert_eq!(exp(1.0, 0.0, 2.0).en(&[0.5]), [0.75]);
    let f = Funcion {
        dominio: vec![UNO],
        rango: vec![],
        clase: Clase::Tramos {
            funciones: vec![exp(0.0, 1.0, 1.0), exp(5.0, 7.0, 1.0)],
            limites: vec![0.25],
            codifica: vec![UNO, (1.0, 0.0)],
        },
    };
    assert_eq!(f.en(&[0.125]), [0.5]);
    assert_eq!(f.en(&[0.25]), [7.0]);
    assert_eq!(f.en(&[1.0]), [5.0]);
    assert_eq!(f.en(&[9.0]), [5.0]);
}

#[test]
fn muestreada() {
    let m = Muestras::new(vec![2, 2], 8, vec![UNO, UNO], &[UNO], &[0, 255, 255, 0]).expect("vale");
    let f = Funcion { dominio: vec![UNO, UNO], rango: vec![UNO], clase: Clase::Muestras(m) };
    assert_eq!(f.en(&[0.0, 0.0]), [0.0]);
    assert_eq!(f.en(&[1.0, 0.0]), [1.0]);
    assert_eq!(f.en(&[1.0, 1.0]), [0.0]);
    assert_eq!(f.en(&[0.5, 0.5]), [0.5]);
    assert_eq!(f.en(&[0.25, 0.0]), [0.25]);
}

#[test]
fn operadores_sueltos() {
    let f = |s: &str| {
        let p = Programa::new(s.as_bytes(), &[UNO], 1).expect("vale");
        let mut sal = vec![vec![0.0]];
        p.evaluar(1, &[vec![0.5]], &mut sal);
        sal[0][0]
    };
    assert_eq!(f("{ 3 add }"), 3.5);
    assert_eq!(f("{ pop 7 2 idiv }"), 3.0);
    assert_eq!(f("{ pop -7 2 mod }"), -1.0);
    assert_eq!(f("{ pop 1 0 atan }"), 90.0);
    assert_eq!(f("{ pop -2.5 round }"), -2.0);
    assert_eq!(f("{ pop 5 3 and }"), 1.0);
    assert_eq!(f("{ pop 1 4 bitshift }"), 16.0);
    assert_eq!(f("{ 0.4 gt { 1 } { 2 } ifelse }"), 1.0);
    assert_eq!(f("{ 0.4 gt true and not { 1 } { 2 } ifelse }"), 2.0);
    assert_eq!(f("{ pop 1 2 3 3 1 roll pop pop }"), 3.0);
}

#[test]
fn sin_saber_la_altura_de_la_pila() {
    assert_eq!(igual("{ dup 0.5 gt { 1 } if exch pop }", &[UNO], 1, 100), 0);
}

const MANDEL: &str = "2 copy dup mul exch dup mul add 4 lt { 2 copy mul 2 mul 3 1 roll dup mul exch dup mul exch sub 4 index add exch 3 index add 3 -1 roll 1 add 3 1 roll } if\n";
/// Lo mismo, escrito de otra manera.
const MANDEL2: &str = "2 copy dup mul exch dup exch mul exch add 4 exch gt { 2 copy mul 2 exch mul 3 -2 roll dup mul exch dup mul exch sub 4 index exch add 2 1 roll 3 index exch add 3 2 roll 1 exch add 3 -2 roll } if\n";

fn mandel(n: usize, cola: &str) -> String {
    let mut s = String::from("{ 0 0 0\n");
    (0..n).for_each(|i| s += if i * i % 7 < 3 { MANDEL } else { MANDEL2 });
    s + cola + " pop pop 3 1 roll pop pop }"
}

#[test]
fn mandelbrot_con_bucle() {
    assert_eq!(igual(&mandel(700, ""), &[(-2.1, 0.7), (-1.4, 1.4)], 1, 3000), 1);
}

#[test]
fn mandelbrot_con_ciclos_exactos() {
    // Dentro del cardioide los puntos caen en ciclos: todas las vueltas saltadas han de contar.
    assert_eq!(igual(&mandel(5000, ""), &[(-0.2, 0.2), (-0.2, 0.2)], 1, 300), 1);
}

#[test]
fn bucle_con_trampa_dentro() {
    let trampa = "2 copy 16000 mul sin exch 16000 mul sin mul .85 gt { exch pop 100 exch } if\n";
    let mut s = String::from("{ 0 0 0\n");
    (0..100).for_each(|_| s += MANDEL);
    (0..200).for_each(|_| s = std::mem::take(&mut s) + MANDEL2 + trampa);
    assert_eq!(igual(&(s + " pop pop 3 1 roll pop pop }"), &[(-0.8, 0.4), (-0.6, 0.6)], 1, 2000), 2);
}

#[test]
fn enteros_exactos_en_f32() {
    let mut s = String::from("{ cvi exch cvi exch\n");
    let mut z = 99;
    for i in 0..500 {
        let k = (azar(&mut z) * 4093.0) as u32;
        s += &match i % 3 {
            0 => format!("dup dup mul {k} add 3 2 roll add 4093 mod\n"),
            1 => format!("dup dup mul {k} exch add 3 -1 roll add 4093 mod\n"),
            _ => format!("dup dup mul 3 -1 roll add {k} add 4093 mod\n"),
        };
    }
    igual(&(s.clone() + "}"), &[(0.0, 1000.0), (0.0, 1000.0)], 2, 2000);
    // El resto sin normalizar no puede salir por una comparación ni por otro módulo.
    igual(&(s.clone() + "2 copy lt { exch } if 97 mod }"), &[(0.0, 1000.0), (0.0, 1000.0)], 2, 2000);
    igual(&(s + "2 copy sub abs 3 1 roll add 2 div }"), &[(0.0, 1000.0), (0.0, 1000.0)], 2, 2000);
}

#[test]
fn enteros_que_no_caben_en_f32() {
    let mut s = String::from("{ cvi exch cvi exch\n");
    (0..100).for_each(|i| s += &format!("dup dup mul {i} add 3 2 roll add 8191 mod\n"));
    igual(&(s + "}"), &[(0.0, 1000.0), (0.0, 1000.0)], 2, 1000);
}

#[test]
fn bucle_cuyo_valor_intermedio_se_usa_despues() {
    let mut s = String::from("{ dup 0\n");
    (0..50).for_each(|i| {
        s += "exch dup mul 0.3 sub exch 1 add\n";
        if i == 20 {
            s += "3 -1 roll 2 index add 3 1 roll\n";
        }
    });
    igual(&(s + "}"), &[(-1.0, 1.0)], 3, 200);
}

#[test]
fn programas_al_azar() {
    let ops = [
        "add", "sub", "mul", "dup", "exch", "3 1 roll", "2 copy", "1 index", "neg", "abs", "sin", "cos", "floor", "cvi",
        "2 div", "0.5", "3", "7 mod", "2 copy lt { exch } if", "dup 0 gt { 2 mul } { 1 add } ifelse", "pop", "sqrt", "atan",
    ];
    let mut z = 4242;
    for _ in 0..300 {
        let mut s = String::from("{ 1 2 3 ");
        let mut alto = 5i32;
        for _ in 0..60 {
            let o = ops[(azar(&mut z) * ops.len() as f64) as usize];
            let (pide, cambia) = match o {
                "add" | "sub" | "mul" | "atan" => (2, -1),
                "pop" => (1, -1),
                "dup" | "0.5" | "3" => (1, 1),
                "1 index" => (2, 1),
                "2 copy" => (2, 2),
                "3 1 roll" => (3, 0),
                _ => (2, 0),
            };
            if alto > pide {
                s += o;
                s += " ";
                alto += cambia;
            }
        }
        igual(&(s + "}"), &[(-3.0, 3.0), (-3.0, 3.0)], 1, 40);
    }
}

/// Las mismas dos líneas, cada vez con otras palabras.
fn mandel_variado(n: usize, trampa: bool, s: &mut u64) -> String {
    let mut de = |v: &[&'static str]| v[(azar(s) * v.len() as f64) as usize];
    let mut t = String::new();
    for _ in 0..n {
        let cuad = ["dup mul", "dup exch mul", "1 copy mul", "0 index mul"];
        let rota = ["3 1 roll", "3 -2 roll"];
        t += &format!("2 copy {} exch {} {} ", de(&cuad), de(&cuad), de(&["add", "exch add"]));
        t += de(&["4 lt", "4 exch gt", "4 ge not", "4 exch le not"]);
        t += &format!(" {{ 2 copy {} {} ", de(&["mul", "exch mul"]), de(&["2 mul", "dup add", "2 exch mul", "0.5 div"]));
        t += &format!("{} {} exch {} ", de(&rota), de(&cuad), de(&cuad));
        t += de(&["exch sub 4 index add", "sub neg 4 index exch add", "sub 4 index exch sub", "exch neg add 4 index add"]);
        t += &format!(" {} 3 index add {} ", de(&["exch", "2 1 roll"]), de(&["3 2 roll", "3 -1 roll"]));
        t += &format!("{} {} }} if\n", de(&["1 add", "-1 sub", "1 exch add"]), de(&rota));
        if trampa {
            t += &format!("2 copy 16000 {} sin exch 16000 mul sin ", de(&["mul", "exch mul"]));
            t += &format!("mul {} {{ {} 100 exch }} if\n", de(&[".85 gt", ".850 le not"]), de(&["exch pop", "2 1 roll pop"]));
        }
    }
    t
}

#[test]
fn bucles_escritos_de_mil_maneras() {
    let mut s = 0x9999_1234_5678;
    let cola = " pop pop 3 1 roll pop pop }";
    let uno = format!("{{ 0 0 0\n{}{cola}", mandel_variado(600, false, &mut s));
    assert_eq!(igual(&uno, &[(-2.1, 0.7), (-1.4, 1.4)], 1, 2000), 1);
    let dos = format!("{{ 0 0 0\n{}{}{cola}", mandel_variado(200, false, &mut s), mandel_variado(400, true, &mut s));
    assert_eq!(igual(&dos, &[(-0.8, 0.4), (-0.6, 0.6)], 1, 2000), 2);
    // Un paso que parece igual y no lo es parte el bucle.
    let otro = MANDEL.replace("4 lt", "4 le").replace("3 index add", "3 index sub");
    let tres =
        format!("{{ 0 0 0\n{}{otro}{}{cola}", mandel_variado(200, false, &mut s), mandel_variado(200, false, &mut s));
    assert_eq!(igual(&tres, &[(-2.1, 0.7), (-1.4, 1.4)], 1, 2000), 2);
}

#[test]
fn signos_y_valores_raros() {
    let d = [(-2.0, 2.0), (-1.0, 1.0)];
    for f in [
        "sub neg", "neg exch neg exch sub", "neg add neg", "neg mul", "0 exch sub sub", "2 copy sub 3 1 roll exch sub sub",
        "-1 mul sub", "exch 4 div exch 3 div add", "-8 div mul", "0 mul exch 0 mul neg div", "0 mul neg atan",
        "pop dup dup sub neg exch dup sub exch atan", "0 add exch 0 sub add", "lt not not { 1 } { 2 } ifelse",
        "eq not { 1 } { 2 } ifelse", "ne { 1 } { 2 } ifelse",
    ] {
        igual(&format!("{{ {f} }}"), &d, 1, 500);
    }
    // Con un NaN de por medio (infinito menos infinito), las comparaciones van a una.
    for c in ["lt", "le", "gt", "ge", "eq", "ne", "lt not", "le not", "gt not", "ge not", "eq not"] {
        let f = format!("{{ pop 1e300 mul 1e300 mul dup sub 1 {c} {{ 1 }} {{ 2 }} ifelse }}");
        igual(&f, &d, 1, 100);
        igual(&f.replace("pop", "exch pop 1 exch").replace("1e300 mul 1", "1"), &d, 1, 100);
    }
}

#[test]
fn rondas_lineales_y_cuadradas() {
    let mut z = 4242;
    for p in [2u32, 16, 997, 3671, 4001, 4093] {
        for n in [9, 10, 11, 60, 61, 700] {
            let mut s = String::from("{ cvi exch cvi exch\n");
            let mut va = |n: usize| (azar(&mut z) * n as f64) as usize;
            let mut seguidas = 0;
            for _ in 0..n {
                let (c, k) = (va(p as usize), va(p as usize));
                // Rachas lineales de todas las longitudes.
                if seguidas == 0 {
                    seguidas = va(7);
                    s += "dup dup mul";
                } else {
                    seguidas -= 1;
                    s += &[format!("dup {c} mul"), format!("{c} 1 index mul"), format!("dup {c} exch mul")][va(3)];
                }
                s += &[
                    format!(" {k} add 3 2 roll add {p} mod\n"),
                    format!(" {k} exch add 3 -1 roll exch add {p} mod\n"),
                    format!(" 3 -1 roll add {k} add {p} mod\n"),
                ][va(3)];
            }
            igual(&(s.clone() + "}"), &[(0.0, 4000.0), (0.0, 4000.0)], 2, 300);
            igual(&(s + "2 copy lt { exch } if 7 mod }"), &[(0.0, 100.0), (0.0, 4000.0)], 2, 300);
        }
    }
}

#[test]
fn cse_alto_abanico_y_decimales() {
    // Más de 16 nodos distintos que comparten el mismo operando máximo (desborda la cadena en L1 a `ya`),
    // y repetición de expresiones para comprobar que el CSE sigue siendo exacto.
    let mut s = String::from("{ dup mul ");
    for k in 1..=24 {
        s += &format!("dup {k}.25 add exch ");
    }
    for k in 1..=24 {
        s += &format!("dup {k}.25 add exch ");
    }
    s += "pop ";
    for _ in 0..47 {
        s += "add ";
    }
    s += "-0.85 add +.125 sub 1.2345678901234567 add }";
    igual(&s, &[(-5.0, 5.0)], 1, 200);
}
