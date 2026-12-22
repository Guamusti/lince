use std::sync::Arc;

use raster::{Caja, Matriz, Mezcla, Pluma, Remate, Union};

use crate::color::Espacio;
use crate::objetos::{MascaraSuave, Uso};
use crate::texto::EstadoTexto;

/// El color vigente: liso, o un patrón.
#[derive(Clone)]
pub struct Color {
    pub espacio: Arc<Espacio>,
    /// Ya convertido a RGB en [0, 1].
    pub rgb: [f32; 3],
    pub patron: Option<Arc<Uso>>,
}

impl Color {
    fn negro() -> Color {
        Color { espacio: Arc::new(Espacio::Gris), rgb: [0.0; 3], patron: None }
    }

    fn igual(&self, o: &Color) -> bool {
        self.rgb == o.rgb
            && match (&self.patron, &o.patron) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }
}

/// Estado gráfico (ISO 32000-1, 8.4).
#[derive(Clone)]
pub struct Estado {
    pub ctm: Matriz,
    pub relleno: Color,
    pub trazo: Color,
    pub alfa_relleno: f32,
    pub alfa_trazo: f32,
    pub mezcla: Mezcla,
    pub mascara: Option<Arc<MascaraSuave>>,
    pub pluma: Arc<Pluma>,
    pub texto: EstadoTexto,
    /// Caja que contiene el recorte vigente, en píxeles.
    pub visible: Caja,
    /// Si el recorte vigente es exactamente `visible`: lo que cabe dentro no lo nota.
    pub recto: bool,
}

impl Estado {
    pub fn new(ctm: Matriz, visible: Caja) -> Self {
        Self {
            ctm,
            relleno: Color::negro(),
            trazo: Color::negro(),
            alfa_relleno: 1.0,
            alfa_trazo: 1.0,
            mezcla: Mezcla::Normal,
            mascara: None,
            pluma: Arc::new(Pluma {
                grosor: 1.0,
                remate: Remate::Plano,
                union: Union::Inglete,
                limite_inglete: 10.0,
                guiones: vec![],
                fase: 0.0,
            }),
            texto: EstadoTexto::default(),
            visible,
            recto: true,
        }
    }

    /// El estado con el que empieza un grupo de transparencia.
    pub fn limpio(o: &Estado) -> Estado {
        Estado { alfa_relleno: 1.0, alfa_trazo: 1.0, mezcla: Mezcla::Normal, mascara: None, ..o.clone() }
    }

    /// Deja de compartir con otros intérpretes las cuentas que se tocan en cada operador.
    pub fn separar(&mut self) {
        self.texto.separar();
        self.pluma = Arc::new(Pluma::clone(&self.pluma));
        for c in [&mut self.relleno, &mut self.trazo] {
            let e = match &*c.espacio {
                Espacio::Gris => Espacio::Gris,
                Espacio::Rgb => Espacio::Rgb,
                Espacio::Cmyk => Espacio::Cmyk,
                _ => continue,
            };
            c.espacio = Arc::new(e);
        }
    }

    /// Si un formulario se vería igual con uno que con otro (sin contar dónde cae).
    pub fn mismo_dibujo(&self, o: &Estado) -> bool {
        self.relleno.igual(&o.relleno)
            && self.trazo.igual(&o.trazo)
            && self.alfa_relleno == o.alfa_relleno
            && self.alfa_trazo == o.alfa_trazo
            && self.mezcla == o.mezcla
            && self.mascara.is_none()
            && o.mascara.is_none()
            && self.pluma == o.pluma
            && self.texto == o.texto
    }
}
