use raster::Matriz;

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

/// Un color ya convertido a RGB en [0, 1].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color(pub [f32; 3]);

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
#[derive(Debug, Clone)]
pub struct Estado {
    pub ctm: Matriz,
    pub espacio_relleno: Espacio,
    pub espacio_trazo: Espacio,
    pub relleno: Color,
    pub trazo: Color,
    pub grosor: f64,
    pub remate: i64,
    pub union: i64,
}

impl Estado {
    pub fn new(ctm: Matriz) -> Self {
        Self {
            ctm,
            espacio_relleno: Espacio::Gris,
            espacio_trazo: Espacio::Gris,
            relleno: Color::NEGRO,
            trazo: Color::NEGRO,
            grosor: 1.0,
            remate: 0,
            union: 0,
        }
    }
}
