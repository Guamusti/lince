//! Apariencia de las anotaciones y de los campos de formulario (ISO 32000-1, 12.5).

use std::sync::Arc;

use raster::{Caja, Matriz, Mezcla, Punto, Regla, Trayecto};
use sintaxis::{Dic, Objeto, Ref, Resultado};

use crate::color::{Espacio, entero, numeros};
use crate::contenido::Interprete;
use crate::objetos::{caja, matriz};

/// Anotaciones que se dibujan por página, como mucho.
const TOPE: usize = 100_000;
/// Bits de `/F`: oculta y no visible en pantalla.
const NO_SE_VE: i64 = 1 << 1 | 1 << 5;
/// Bit de `/F`: no gira con la página.
const NO_GIRA: i64 = 1 << 4;
/// Distancia de los puntos de control de un cuarto de círculo.
const KAPPA: f64 = 0.552_284_749_830_793_4;

impl Interprete<'_> {
    /// Pinta encima de la página las apariencias normales (`/AP /N`) de sus anotaciones, y las de las
    /// más corrientes que no la traen.
    pub fn anotaciones(&mut self, pagina: &Dic, giro: u32, sin_campos: bool) -> Resultado<()> {
        let Some(v) = pagina.get(b"Annots").and_then(|o| self.doc.resolver(o).ok()) else { return Ok(()) };
        for o in v.como_array().unwrap_or_default().iter().take(TOPE) {
            let Ok(a) = self.doc.resolver(o) else { continue };
            if let Some(d) = a.como_dic() {
                if sin_campos && self.es_campo(d) {
                    continue;
                }
                self.guardar();
                let r = self.anotacion(d, giro);
                self.restaurar()?;
                r?;
            }
        }
        Ok(())
    }

    /// Si es un campo que se rellena. Una firma no lo es: solo se mira.
    fn es_campo(&self, d: &Dic) -> bool {
        let es = |d: &Dic, k: &[u8], v: &[u8]| {
            d.get(k).and_then(|o| self.doc.resolver(o).ok()).map(|o| o.es_nombre(v))
        };
        if es(d, b"Subtype", b"Widget") != Some(true) {
            return false;
        }
        let padre = || es(self.doc.resolver(d.get(b"Parent")?).ok()?.como_dic()?, b"FT", b"Sig");
        es(d, b"FT", b"Sig").or_else(padre) != Some(true)
    }

    fn anotacion(&mut self, d: &Dic, giro: u32) -> Resultado<()> {
        let doc = self.doc;
        let banderas = entero(doc, d, b"F").unwrap_or(0);
        let Some(tipo) = d.get(b"Subtype").and_then(|o| doc.resolver(o).ok()) else { return Ok(()) };
        if banderas & NO_SE_VE != 0 || tipo.es_nombre(b"Popup") || self.oculto(d) {
            return Ok(());
        }
        let [x0, y0, x1, y1] = numeros(doc, d.get(b"Rect"))[..] else { return Ok(()) };
        let rect = Caja::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
        if banderas & NO_GIRA != 0 && giro != 0 {
            // Se queda derecha, sujeta por la esquina de arriba a la izquierda.
            let (s, c) = [(0.0, 1.0), (1.0, 0.0), (0.0, -1.0), (-1.0, 0.0)][giro as usize / 90 % 4];
            let m = Matriz::mover(rect.x0, rect.y1)
                .tras(&Matriz::new(c, s, -s, c, 0.0, 0.0))
                .tras(&Matriz::mover(-rect.x0, -rect.y1));
            self.estado.ctm = self.estado.ctm.tras(&m);
        }
        let Some((v, clave)) = self.apariencia(d) else {
            // Con `/AP` pero sin nada para su estado, no se ve.
            let tipo = tipo.como_nombre().map_or(&b""[..], |n| n.bytes());
            return if d.contiene(b"AP") { Ok(()) } else { self.sin_apariencia(d, tipo, &rect) };
        };
        let Objeto::Flujo(f) = &*v else { return Ok(()) };
        // La caja de la apariencia, con su matriz puesta, se lleva al rectángulo de la anotación.
        let Some(c) = caja(doc, &f.dic).map(|b| b.por(&matriz(doc, &f.dic))) else { return Ok(()) };
        let escala = |r: f64, c: f64| if c > 0.0 { r / c } else { 1.0 };
        let (sx, sy) = (escala(rect.ancho(), c.ancho()), escala(rect.alto(), c.alto()));
        let a = Matriz::new(sx, 0.0, 0.0, sy, rect.x0 - c.x0 * sx, rect.y0 - c.y0 * sy);
        self.estado.ctm = self.estado.ctm.tras(&a);
        self.formulario(f, clave)
    }

    /// El formulario de `/AP /N`; si hay uno por estado, el de `/AS`.
    fn apariencia(&self, d: &Dic) -> Option<(Arc<Objeto>, Option<Ref>)> {
        let doc = self.doc;
        let ap = doc.resolver(d.get(b"AP")?).ok()?;
        let n = ap.como_dic()?.get(b"N")?;
        let v = doc.resolver(n).ok()?;
        if matches!(&*v, Objeto::Flujo(_)) {
            return Some((v.compartido(), n.como_ref()));
        }
        let estado = doc.resolver(d.get(b"AS")?).ok()?;
        let n = v.como_dic()?.get(estado.como_nombre()?.bytes())?;
        Some((doc.resolver(n).ok()?.compartido(), n.como_ref()))
    }

    /// Un color de anotación: sin componentes es transparente.
    fn color_de(&self, d: &Dic, k: &[u8]) -> Option<[f32; 3]> {
        let c = numeros(self.doc, d.get(k));
        match c.len() {
            1 => Some(Espacio::Gris.rgb(&c)),
            3 => Some(Espacio::Rgb.rgb(&c)),
            4 => Some(Espacio::Cmyk.rgb(&c)),
            _ => None,
        }
    }

    /// Grosor del borde y guiones: `/BS`, o si no, `/Border`.
    fn borde(&mut self, d: &Dic) -> f64 {
        let doc = self.doc;
        let mut guiones = vec![];
        let grosor = if let Some(b) = d.get(b"BS").and_then(|o| doc.resolver(o).ok())
            && let Some(b) = b.como_dic()
        {
            if b.get(b"S").and_then(|o| doc.resolver(o).ok()).is_some_and(|s| s.es_nombre(b"D")) {
                guiones = numeros(doc, b.get(b"D"));
                if guiones.is_empty() {
                    guiones = vec![3.0];
                }
            }
            b.get(b"W").and_then(|o| doc.numero(o)).unwrap_or(1.0)
        } else if let Some(b) = d.get(b"Border").and_then(|o| doc.resolver(o).ok()) {
            let a = b.como_array().unwrap_or_default();
            guiones = numeros(doc, a.get(3));
            a.get(2).and_then(|o| doc.numero(o)).unwrap_or(1.0)
        } else {
            1.0
        };
        self.linea(b"LW", grosor);
        self.guiones(guiones, 0.0);
        grosor
    }

    fn sin_apariencia(&mut self, d: &Dic, tipo: &[u8], rect: &Caja) -> Resultado<()> {
        let doc = self.doc;
        let alfa = d.get(b"CA").and_then(|o| doc.numero(o)).map_or(1.0, |v| v.clamp(0.0, 1.0) as f32);
        (self.estado.alfa_relleno, self.estado.alfa_trazo) = (alfa, alfa);
        let color = self.color_de(d, b"C");
        let m = self.estado.ctm;
        let p = |x: f64, y: f64| m.aplicar(Punto::new(x, y));
        let mut t = Trayecto::new();
        match tipo {
            b"Highlight" | b"Underline" | b"StrikeOut" | b"Squiggly" => {
                let Some(color) = color else { return Ok(()) };
                let q = numeros(doc, d.get(b"QuadPoints"));
                let lados = [rect.x0, rect.y1, rect.x1, rect.y1, rect.x0, rect.y0, rect.x1, rect.y0];
                let cuadros = if q.len() >= 8 { q.as_chunks::<8>().0 } else { &[lados] };
                if tipo == b"Highlight" {
                    self.estado.mezcla = Mezcla::Multiply;
                    self.estado.relleno.rgb = color;
                    for &[ax, ay, bx, by, cx, cy, dx, dy] in cuadros {
                        t.poligono([p(ax, ay), p(bx, by), p(dx, dy), p(cx, cy)]);
                        self.rellenar_path(&t, Regla::NoNulo)?;
                        t.vaciar();
                    }
                    return Ok(());
                }
                self.estado.trazo.rgb = color;
                // A qué altura va la raya, de la base a lo alto del texto.
                let k = if tipo == b"StrikeOut" { 0.45 } else { 0.08 };
                for &[ax, ay, bx, by, cx, cy, dx, dy] in cuadros {
                    self.linea(b"LW", (ax - cx).hypot(ay - cy) / 16.0);
                    t.mover(p(cx + k * (ax - cx), cy + k * (ay - cy)));
                    t.linea(p(dx + k * (bx - dx), dy + k * (by - dy)));
                    t.terminar();
                    self.trazar_path(&t)?;
                    t.vaciar();
                }
                return Ok(());
            }
            b"Square" | b"Circle" => {
                let w = self.borde(d) * 0.5;
                let r = numeros(doc, d.get(b"RD"));
                let r: [f64; 4] = r.try_into().unwrap_or([0.0; 4]);
                let (x0, y0, x1, y1) = (rect.x0 + r[0] + w, rect.y0 + r[1] + w, rect.x1 - r[2] - w, rect.y1 - r[3] - w);
                if tipo == b"Square" {
                    t.poligono([p(x0, y0), p(x1, y0), p(x1, y1), p(x0, y1)]);
                } else {
                    let (cx, cy, a, b) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0, (x1 - x0) / 2.0, (y1 - y0) / 2.0);
                    let c = |u: f64, v: f64| p(cx + a * u, cy + b * v);
                    t.mover(c(1.0, 0.0));
                    for (s, k) in [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)] {
                        let g = |u: f64, v: f64| c(s * u - k * v, k * u + s * v);
                        t.curva(g(1.0, KAPPA), g(KAPPA, 1.0), g(0.0, 1.0));
                    }
                    t.cerrar();
                }
            }
            b"Line" | b"PolyLine" | b"Polygon" | b"Ink" => {
                const TOPE_PUNTOS_ANOT: usize = 2_000_000;
                self.borde(d);
                let mut total_pts = 0usize;
                let mut anadir = |v: &[f64]| -> bool {
                    for (i, q) in v.as_chunks::<2>().0.iter().enumerate() {
                        if total_pts >= TOPE_PUNTOS_ANOT {
                            break;
                        }
                        let q = p(q[0], q[1]);
                        if i == 0 { t.mover(q) } else { t.linea(q) }
                        total_pts += 1;
                    }
                    if tipo == b"Polygon" {
                        t.cerrar();
                    }
                    total_pts < TOPE_PUNTOS_ANOT
                };
                match tipo {
                    b"Line" => {
                        anadir(&numeros(doc, d.get(b"L")));
                    }
                    b"Ink" => {
                        let Some(v) = d.get(b"InkList").and_then(|o| doc.resolver(o).ok()) else { return Ok(()) };
                        let mut vistas = std::collections::HashSet::new();
                        for o in v.como_array().unwrap_or_default() {
                            if let Some(r) = o.como_ref()
                                && !vistas.insert(r)
                            {
                                continue;
                            }
                            if !anadir(&numeros(doc, Some(o))) {
                                break;
                            }
                        }
                    }
                    _ => {
                        anadir(&numeros(doc, d.get(b"Vertices")));
                    }
                }
            }
            _ => return Ok(()),
        }
        t.terminar();
        if let Some(c) = self.color_de(d, b"IC").filter(|_| matches!(tipo, b"Square" | b"Circle" | b"Polygon")) {
            self.estado.relleno.rgb = c;
            self.rellenar_path(&t, Regla::NoNulo)?;
        }
        if let Some(c) = color.filter(|_| self.estado.pluma.grosor > 0.0) {
            self.estado.trazo.rgb = c;
            self.trazar_path(&t)?;
        }
        Ok(())
    }
}
