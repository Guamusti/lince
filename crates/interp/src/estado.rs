use std::sync::Arc;

use raster::{Caja, Mascara, Matriz, Mezcla, Pluma, Remate, Union};

/// Un color ya convertido a RGB en [0, 1].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color(pub [f32; 3]);

/// Espacio de color de dispositivo (los demás llegan en la fase 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Espacio {
    Gris,
    Rgb,
    Cmyk,
}

impl Espacio {
    pub fn componentes(self) -> usize {
        match self {
            Espacio::Gris => 1,
            Espacio::Rgb => 3,
            Espacio::Cmyk => 4,
        }
    }
}

impl Color {
    pub const NEGRO: Color = Color([0.0; 3]);

    pub fn desde(espacio: Espacio, c: &[f64]) -> Color {
        let v = |i: usize| c.get(i).copied().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
        match espacio {
            Espacio::Gris => Color([v(0); 3]),
            Espacio::Rgb => Color([v(0), v(1), v(2)]),
            // Conversión ingenua (ISO 32000-1, 10.3.5); la gestión de color llega más tarde.
            Espacio::Cmyk => {
                let k = v(3);
                Color([(1.0 - v(0)) * (1.0 - k), (1.0 - v(1)) * (1.0 - k), (1.0 - v(2)) * (1.0 - k)])
            }
        }
    }
}

/// Estado gráfico (ISO 32000-1, 8.4).
#[derive(Clone)]
pub struct Estado {
    pub ctm: Matriz,
    pub espacio_relleno: Espacio,
    pub espacio_trazo: Espacio,
    pub relleno: Color,
    pub trazo: Color,
    pub alfa_relleno: f32,
    pub alfa_trazo: f32,
    pub mezcla: Mezcla,
    pub mascara: Option<Arc<Mascara>>,
    pub pluma: Arc<Pluma>,
    /// Caja que contiene el recorte vigente, en píxeles.
    pub visible: Caja,
}

impl Estado {
    pub fn new(ctm: Matriz, visible: Caja) -> Self {
        Self {
            ctm,
            espacio_relleno: Espacio::Gris,
            espacio_trazo: Espacio::Gris,
            relleno: Color::NEGRO,
            trazo: Color::NEGRO,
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
            visible,
        }
    }
}
