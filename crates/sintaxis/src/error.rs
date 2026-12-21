use filtros::ErrorFiltro;

/// Error al leer un PDF. Siempre un mensaje legible: nunca se entra en pánico por un fichero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

pub type Resultado<T> = Result<T, Error>;

impl Error {
    pub fn new(m: impl Into<String>) -> Self {
        Self(m.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<ErrorFiltro> for Error {
    fn from(e: ErrorFiltro) -> Self {
        Self(e.0)
    }
}

impl From<Error> for ErrorFiltro {
    fn from(e: Error) -> Self {
        ErrorFiltro(e.0)
    }
}

/// Atajo: `return Err(error!("..."))`.
#[macro_export]
macro_rules! error {
    ($($t:tt)*) => { $crate::Error(format!($($t)*)) };
}
