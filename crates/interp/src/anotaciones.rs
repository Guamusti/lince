//! Apariencia de las anotaciones y de los campos de formulario (ISO 32000-1, 12.5.5).

use raster::{Caja, Matriz};
use sintaxis::{Dic, Objeto, Ref, Resultado};

use crate::color::{entero, numeros};
use crate::contenido::Interprete;
use crate::objetos::{caja, matriz};

/// Anotaciones que se dibujan por página, como mucho.
const TOPE: usize = 100_000;
/// Bits de `/F`: oculta y no visible en pantalla.
const NO_SE_VE: i64 = 1 << 1 | 1 << 5;

impl Interprete<'_> {
    /// Pinta encima de la página las apariencias normales (`/AP /N`) de sus anotaciones.
    pub fn anotaciones(&mut self, pagina: &Dic) -> Resultado<()> {
        let Some(v) = pagina.get(b"Annots").and_then(|o| self.doc.resolver(o).ok()) else { return Ok(()) };
        for o in v.como_array().unwrap_or_default().iter().take(TOPE) {
            let Ok(a) = self.doc.resolver(o) else { continue };
            if let Some(d) = a.como_dic() {
                self.anotacion(d)?;
            }
        }
        Ok(())
    }

    fn anotacion(&mut self, d: &Dic) -> Resultado<()> {
        let doc = self.doc;
        let es = |k: &[u8], v: &[u8]| d.get(k).and_then(|o| doc.resolver(o).ok()).is_some_and(|o| o.es_nombre(v));
        if entero(doc, d, b"F").unwrap_or(0) & NO_SE_VE != 0 || es(b"Subtype", b"Popup") || self.oculto(d) {
            return Ok(());
        }
        let Some((v, clave)) = self.apariencia(d) else { return Ok(()) };
        let Objeto::Flujo(f) = &*v else { return Ok(()) };
        let [x0, y0, x1, y1] = numeros(doc, d.get(b"Rect"))[..] else { return Ok(()) };
        let rect = Caja::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
        // La caja de la apariencia, con su matriz puesta, se lleva al rectángulo de la anotación.
        let Some(c) = caja(doc, &f.dic).map(|b| b.por(&matriz(doc, &f.dic))) else { return Ok(()) };
        let escala = |r: f64, c: f64| if c > 0.0 { r / c } else { 1.0 };
        let (sx, sy) = (escala(rect.ancho(), c.ancho()), escala(rect.alto(), c.alto()));
        let a = Matriz::new(sx, 0.0, 0.0, sy, rect.x0 - c.x0 * sx, rect.y0 - c.y0 * sy);
        self.guardar();
        self.estado.ctm = self.estado.ctm.tras(&a);
        let r = self.formulario(f, clave);
        self.restaurar()?;
        r
    }

    /// El formulario de `/AP /N`; si hay uno por estado, el de `/AS`.
    fn apariencia(&self, d: &Dic) -> Option<(std::sync::Arc<Objeto>, Option<Ref>)> {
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
}
