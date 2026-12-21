//! Objetos PDF (ISO 32000-1, 7.3).

/// Un nombre (`/Tipo`), con los escapes `#xx` ya resueltos. Los cortos (casi todos) se guardan
/// sin reservar memoria.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Nombre(Repr);

#[derive(Clone, PartialEq, Eq, Hash)]
enum Repr {
    Corto { n: u8, b: [u8; 22] },
    Largo(Box<[u8]>),
}

impl Default for Nombre {
    fn default() -> Self {
        Nombre::new(b"")
    }
}

impl Nombre {
    pub fn new(s: &[u8]) -> Self {
        if s.len() <= 22 {
            let mut b = [0u8; 22];
            b[..s.len()].copy_from_slice(s);
            Nombre(Repr::Corto { n: s.len() as u8, b })
        } else {
            Nombre(Repr::Largo(s.into()))
        }
    }
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        match &self.0 {
            Repr::Corto { n, b } => &b[..*n as usize],
            Repr::Largo(b) => b,
        }
    }
    #[inline]
    pub fn es(&self, b: &[u8]) -> bool {
        self.bytes() == b
    }
    pub fn texto(&self) -> String {
        String::from_utf8_lossy(self.bytes()).into_owned()
    }
}

impl std::fmt::Debug for Nombre {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "/{}", String::from_utf8_lossy(self.bytes()))
    }
}

/// Referencia indirecta `num gen R`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Ref {
    pub num: u32,
    pub generacion: u16,
}

/// Diccionario. Pocas claves casi siempre: búsqueda lineal; con claves repetidas gana la última.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Dic(pub Vec<(Nombre, Objeto)>);

impl Dic {
    pub fn get(&self, clave: &[u8]) -> Option<&Objeto> {
        self.0.iter().rev().find(|(k, _)| k.bytes() == clave).map(|(_, v)| v)
    }
    pub fn contiene(&self, clave: &[u8]) -> bool {
        self.get(clave).is_some()
    }
    /// Cambia el valor de una clave, o la añade.
    pub fn poner(&mut self, clave: Nombre, valor: Objeto) {
        self.0.retain(|e| e.0 != clave);
        self.insertar(clave, valor);
    }
    pub fn insertar(&mut self, clave: Nombre, valor: Objeto) {
        self.0.push((clave, valor));
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// `/Type`, si es un nombre.
    pub fn tipo(&self) -> Option<&Nombre> {
        self.get(b"Type").and_then(Objeto::como_nombre)
    }
}

/// Un stream: su diccionario y dónde empiezan sus datos en la fuente.
#[derive(Debug, Clone, PartialEq)]
pub struct Flujo {
    pub dic: Dic,
    /// Desplazamiento del primer byte de datos (tras `stream` y su fin de línea).
    pub inicio: u64,
    /// El objeto al que pertenece: hace falta para descifrarlo. `None` en las imágenes en línea.
    pub objeto: Option<Ref>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Objeto {
    #[default]
    Nulo,
    Bool(bool),
    Entero(i64),
    Real(f64),
    Cadena(Vec<u8>),
    Nombre(Nombre),
    Array(Vec<Objeto>),
    Dic(Dic),
    Flujo(Flujo),
    Ref(Ref),
}

impl Objeto {
    pub fn como_numero(&self) -> Option<f64> {
        match *self {
            Objeto::Entero(i) => Some(i as f64),
            Objeto::Real(r) => Some(r),
            _ => None,
        }
    }
    pub fn como_entero(&self) -> Option<i64> {
        match *self {
            Objeto::Entero(i) => Some(i),
            // Hay PDFs que escriben enteros como reales (`/Rotate 90.0`).
            Objeto::Real(r) if r.fract() == 0.0 && r.abs() < 9.0e15 => Some(r as i64),
            _ => None,
        }
    }
    pub fn como_nombre(&self) -> Option<&Nombre> {
        match self {
            Objeto::Nombre(n) => Some(n),
            _ => None,
        }
    }
    pub fn como_dic(&self) -> Option<&Dic> {
        match self {
            Objeto::Dic(d) => Some(d),
            Objeto::Flujo(f) => Some(&f.dic),
            _ => None,
        }
    }
    pub fn como_array(&self) -> Option<&[Objeto]> {
        match self {
            Objeto::Array(a) => Some(a),
            _ => None,
        }
    }
    pub fn como_ref(&self) -> Option<Ref> {
        match *self {
            Objeto::Ref(r) => Some(r),
            _ => None,
        }
    }
    pub fn es_nombre(&self, b: &[u8]) -> bool {
        matches!(self, Objeto::Nombre(n) if n.es(b))
    }
}
