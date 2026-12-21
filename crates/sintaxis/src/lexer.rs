//! Lexer de PDF (ISO 32000-1, 7.2), en streaming. Sirve para objetos y para content streams.

use filtros::Origen;

use crate::{Lector, Nombre, Resultado};

/// Tope por defecto de una cadena: protege de cadenas sin cerrar en ficheros hostiles.
pub const TOPE_CADENA: usize = 64 << 20;

/// Una palabra clave u operador (`obj`, `R`, `re`, `scn`…), guardada sin reservar memoria.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Palabra {
    b: [u8; 23],
    n: u8,
}

impl Palabra {
    pub fn new(s: &[u8]) -> Self {
        let mut p = Palabra { b: [0; 23], n: 0 };
        for &c in s.iter().take(23) {
            p.empujar(c);
        }
        p
    }
    /// Como `new`, pero una palabra de más de 23 bytes queda marcada como larga.
    #[inline]
    fn new_o_larga(s: &[u8]) -> Self {
        let mut p = Palabra { b: [0; 23], n: 0 };
        if s.len() <= 23 {
            p.b[..s.len()].copy_from_slice(s);
            p.n = s.len() as u8;
        } else {
            p.b.copy_from_slice(&s[..23]);
            p.n = 255;
        }
        p
    }

    #[inline]
    fn empujar(&mut self, c: u8) {
        // Una palabra de más de 23 bytes no es ningún operador: se trunca y no coincidirá con
        // nada (n = 255 la marca como larga).
        if (self.n as usize) < self.b.len() {
            self.b[self.n as usize] = c;
            self.n += 1;
        } else {
            self.n = 255;
        }
    }
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        if self.n == 255 { &self.b[..] } else { &self.b[..self.n as usize] }
    }
    #[inline]
    pub fn es(&self, s: &[u8]) -> bool {
        self.n != 255 && self.bytes() == s
    }
    pub fn es_larga(&self) -> bool {
        self.n == 255
    }
}

impl std::fmt::Debug for Palabra {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Palabra({})", String::from_utf8_lossy(self.bytes()))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Entero(i64),
    Real(f64),
    Cadena(Vec<u8>),
    Nombre(Nombre),
    AbreArray,
    CierraArray,
    AbreDic,
    CierraDic,
    AbreLlave,
    CierraLlave,
    Palabra(Palabra),
    Fin,
}

/// Clase de cada byte: 0 regular, 1 blanco, 2 delimitador.
const CLASE: [u8; 256] = {
    let mut t = [0u8; 256];
    let blancos = [b' ', b'\n', b'\r', b'\t', 0x0c, 0x00];
    let mut i = 0;
    while i < blancos.len() {
        t[blancos[i] as usize] = 1;
        i += 1;
    }
    let delim = b"()<>[]{}/%";
    let mut i = 0;
    while i < delim.len() {
        t[delim[i] as usize] = 2;
        i += 1;
    }
    t
};

#[inline]
pub fn es_blanco(c: u8) -> bool {
    CLASE[c as usize] == 1
}

#[inline]
pub fn es_regular(c: u8) -> bool {
    CLASE[c as usize] == 0
}

/// Longitud del token regular al principio de `v`, si termina dentro de `v` (le sigue un
/// blanco o un delimitador). Si llega al final de la ventana no se sabe dónde acaba: `None`.
#[inline]
fn regular_en(v: &[u8]) -> Option<usize> {
    v.iter().position(|&c| CLASE[c as usize] != 0)
}

/// Número entero o real escrito sin rarezas (`-12`, `3.25`, `.5`): la ruta rápida. Cualquier
/// otra forma devuelve `None` y la lee el camino normal.
#[inline]
fn numero_simple(t: &[u8]) -> Option<Token> {
    let (neg, cifras) = match t.first()? {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    if cifras.is_empty() || cifras.len() > 18 {
        return None;
    }
    let mut entero: i64 = 0;
    let mut punto = None;
    for (i, &c) in cifras.iter().enumerate() {
        match c {
            b'0'..=b'9' => entero = entero * 10 + (c - b'0') as i64,
            b'.' if punto.is_none() => punto = Some(i),
            _ => return None,
        }
    }
    match punto {
        None => Some(Token::Entero(if neg { -entero } else { entero })),
        Some(_) if cifras.len() == 1 => None, // "." suelto
        Some(_) => {
            // Redondeo correcto: lo hace la biblioteca estándar.
            let v: f64 = std::str::from_utf8(cifras).ok()?.parse().ok()?;
            Some(Token::Real(if neg { -v } else { v }))
        }
    }
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

pub struct Lexer<O: Origen> {
    pub lector: Lector<O>,
    pub tope_cadena: usize,
}

impl<O: Origen> Lexer<O> {
    pub fn new(lector: Lector<O>) -> Self {
        Self { lector, tope_cadena: TOPE_CADENA }
    }

    pub fn posicion(&self) -> u64 {
        self.lector.posicion()
    }

    /// Salta blancos y comentarios.
    pub fn saltar_blancos(&mut self) -> Resultado<()> {
        loop {
            let v = self.lector.ventana();
            let blancos = v.iter().take_while(|&&c| es_blanco(c)).count();
            if blancos > 0 {
                self.lector.consumir(blancos);
                continue;
            }
            match self.lector.mirar()? {
                Some(c) if es_blanco(c) => self.lector.avanzar(),
                Some(b'%') => {
                    while let Some(c) = self.lector.mirar()? {
                        if c == b'\n' || c == b'\r' {
                            break;
                        }
                        self.lector.avanzar();
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    pub fn token(&mut self) -> Resultado<Token> {
        loop {
            self.saltar_blancos()?;
            let Some(c) = self.lector.mirar()? else { return Ok(Token::Fin) };
            return Ok(match c {
                b'0'..=b'9' | b'+' | b'-' | b'.' => {
                    let v = self.lector.ventana();
                    if let Some(n) = regular_en(v)
                        && let Some(t) = numero_simple(&v[..n])
                    {
                        self.lector.consumir(n);
                        t
                    } else {
                        self.numero()?
                    }
                }
                b'/' => {
                    let v = &self.lector.ventana()[1..];
                    if let Some(n) = regular_en(v)
                        && !v[..n].contains(&b'#')
                    {
                        let nombre = Nombre::new(&v[..n]);
                        self.lector.consumir(n + 1);
                        Token::Nombre(nombre)
                    } else {
                        self.lector.avanzar();
                        Token::Nombre(self.nombre()?)
                    }
                }
                b'(' => {
                    self.lector.avanzar();
                    Token::Cadena(self.cadena()?)
                }
                b'<' => {
                    self.lector.avanzar();
                    if self.lector.mirar()? == Some(b'<') {
                        self.lector.avanzar();
                        Token::AbreDic
                    } else {
                        Token::Cadena(self.cadena_hex()?)
                    }
                }
                b'>' => {
                    self.lector.avanzar();
                    if self.lector.mirar()? == Some(b'>') {
                        self.lector.avanzar();
                        Token::CierraDic
                    } else {
                        continue; // '>' suelto: se ignora
                    }
                }
                b'[' => {
                    self.lector.avanzar();
                    Token::AbreArray
                }
                b']' => {
                    self.lector.avanzar();
                    Token::CierraArray
                }
                b'{' => {
                    self.lector.avanzar();
                    Token::AbreLlave
                }
                b'}' => {
                    self.lector.avanzar();
                    Token::CierraLlave
                }
                b')' => {
                    self.lector.avanzar();
                    continue; // ')' suelto: se ignora
                }
                _ => {
                    let v = self.lector.ventana();
                    if let Some(n) = regular_en(v) {
                        let p = Palabra::new_o_larga(&v[..n]);
                        self.lector.consumir(n);
                        return Ok(Token::Palabra(p));
                    }
                    let mut p = Palabra::new(b"");
                    while let Some(c) = self.lector.mirar()? {
                        if !es_regular(c) {
                            break;
                        }
                        p.empujar(c);
                        self.lector.avanzar();
                    }
                    Token::Palabra(p)
                }
            });
        }
    }

    /// Número: `[+-]?(\d+\.?\d*|\.\d+)`. Lo que no cuadra se lee con la misma tolerancia que
    /// los lectores habituales: signos repetidos se ignoran y la basura final se descarta.
    fn numero(&mut self) -> Resultado<Token> {
        let mut neg = false;
        let mut cifras = [0u8; 64];
        let mut n = 0usize; // cifras significativas guardadas (incluido el punto)
        let mut punto = false;
        let mut hay_cifra = false;
        let mut basura = false;
        let mut entero: i64 = 0;
        let mut desborda = false;
        let mut primero = true;
        while let Some(c) = self.lector.mirar()? {
            if !es_regular(c) {
                break;
            }
            self.lector.avanzar();
            match c {
                b'+' | b'-' if primero || (!hay_cifra && !punto) => {
                    if c == b'-' {
                        neg = true;
                    }
                }
                b'0'..=b'9' if !basura => {
                    hay_cifra = true;
                    if !punto {
                        match entero.checked_mul(10).and_then(|v| v.checked_add((c - b'0') as i64)) {
                            Some(v) => entero = v,
                            None => desborda = true,
                        }
                    }
                    if n < cifras.len() {
                        cifras[n] = c;
                        n += 1;
                    } else if !punto {
                        desborda = true;
                    }
                }
                b'.' if !punto && !basura => {
                    punto = true;
                    if n < cifras.len() {
                        cifras[n] = b'.';
                        n += 1;
                    }
                }
                _ => basura = true,
            }
            primero = false;
        }
        if !hay_cifra {
            return Ok(Token::Real(0.0));
        }
        if !punto && !desborda {
            return Ok(Token::Entero(if neg { -entero } else { entero }));
        }
        if desborda && !punto {
            // Entero enorme: como real, aproximado. Ningún PDF válido lo usa para geometría.
            let s = std::str::from_utf8(&cifras[..n]).unwrap_or("0");
            let v: f64 = s.parse().unwrap_or(0.0);
            return Ok(Token::Real(if neg { -v } else { v }));
        }
        // Real: el análisis de la biblioteca estándar redondea correctamente.
        let s = std::str::from_utf8(&cifras[..n]).unwrap_or("0");
        let v: f64 = if s == "." { 0.0 } else { s.parse().unwrap_or(0.0) };
        Ok(Token::Real(if neg { -v } else { v }))
    }

    fn nombre(&mut self) -> Resultado<Nombre> {
        let mut v = Vec::new();
        while let Some(c) = self.lector.mirar()? {
            if !es_regular(c) {
                break;
            }
            self.lector.avanzar();
            if c == b'#' {
                // #xx; si no son dos cifras hexadecimales, el # va tal cual.
                if let Some(h1) = self.lector.mirar()?.and_then(hex) {
                    self.lector.avanzar();
                    if let Some(h2) = self.lector.mirar()?.and_then(hex) {
                        self.lector.avanzar();
                        v.push(h1 << 4 | h2);
                    } else {
                        v.push(b'#');
                        v.push(b"0123456789ABCDEF"[h1 as usize]);
                    }
                    continue;
                }
            }
            if v.len() < self.tope_cadena {
                v.push(c);
            }
        }
        Ok(Nombre::new(&v))
    }

    fn cadena(&mut self) -> Resultado<Vec<u8>> {
        let mut v = Vec::new();
        let mut nivel = 1u32;
        loop {
            let Some(c) = self.lector.siguiente()? else { return Ok(v) }; // sin cerrar: lo que haya
            if v.len() >= self.tope_cadena {
                return Err(crate::error!("cadena de más de {} bytes", self.tope_cadena));
            }
            match c {
                b'(' => {
                    nivel += 1;
                    v.push(c);
                }
                b')' => {
                    nivel -= 1;
                    if nivel == 0 {
                        return Ok(v);
                    }
                    v.push(c);
                }
                b'\r' => {
                    // Fin de línea dentro de la cadena: se normaliza a \n.
                    if self.lector.mirar()? == Some(b'\n') {
                        self.lector.avanzar();
                    }
                    v.push(b'\n');
                }
                b'\\' => {
                    let Some(e) = self.lector.siguiente()? else { return Ok(v) };
                    match e {
                        b'n' => v.push(b'\n'),
                        b'r' => v.push(b'\r'),
                        b't' => v.push(b'\t'),
                        b'b' => v.push(0x08),
                        b'f' => v.push(0x0c),
                        b'0'..=b'7' => {
                            let mut o = (e - b'0') as u32;
                            for _ in 0..2 {
                                match self.lector.mirar()? {
                                    Some(d @ b'0'..=b'7') => {
                                        self.lector.avanzar();
                                        o = o * 8 + (d - b'0') as u32;
                                    }
                                    _ => break,
                                }
                            }
                            v.push(o as u8); // el desbordamiento de \ddd se ignora
                        }
                        b'\r' => {
                            if self.lector.mirar()? == Some(b'\n') {
                                self.lector.avanzar();
                            }
                        }
                        b'\n' => {}
                        otro => v.push(otro), // \( \) \\ y cualquier otro: el carácter
                    }
                }
                _ => v.push(c),
            }
        }
    }

    fn cadena_hex(&mut self) -> Resultado<Vec<u8>> {
        let mut v = Vec::new();
        let mut alto: Option<u8> = None;
        while let Some(c) = self.lector.siguiente()? {
            if c == b'>' {
                break;
            }
            if let Some(h) = hex(c) {
                match alto.take() {
                    Some(a) => v.push(a << 4 | h),
                    None => alto = Some(h),
                }
                if v.len() >= self.tope_cadena {
                    return Err(crate::error!("cadena de más de {} bytes", self.tope_cadena));
                }
            }
        }
        if let Some(a) = alto {
            v.push(a << 4); // cifra impar: se completa con 0
        }
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use filtros::EnMemoria;

    fn tokens(s: &[u8]) -> Vec<Token> {
        let mut lx = Lexer::new(Lector::new(EnMemoria::new(s), 0));
        let mut v = Vec::new();
        loop {
            let t = lx.token().expect("token");
            if t == Token::Fin {
                return v;
            }
            v.push(t);
        }
    }

    #[test]
    fn numeros_de_la_pluma() {
        // Todas las formas que usa generar.py para escribir el mismo número.
        let t = tokens(b"5 5. 5.0 +5 .5 +.5 -.5 0.50 -0 12345678901234567890 1.25e3 - .");
        assert_eq!(
            t,
            vec![
                Token::Entero(5),
                Token::Real(5.0),
                Token::Real(5.0),
                Token::Entero(5),
                Token::Real(0.5),
                Token::Real(0.5),
                Token::Real(-0.5),
                Token::Real(0.5),
                Token::Entero(0),
                Token::Real(12345678901234567890.0),
                Token::Real(1.25),
                Token::Real(0.0),
                Token::Real(0.0),
            ]
        );
    }

    #[test]
    fn real_exacto() {
        // 0.1 tiene que dar el f64 más cercano, no una suma de potencias acumulada.
        assert_eq!(tokens(b"0.1"), vec![Token::Real(0.1)]);
        assert_eq!(tokens(b"-2.000000000001"), vec![Token::Real(-2.000000000001)]);
    }

    #[test]
    fn delimitadores_y_comentarios() {
        let t = tokens(b"<</A[1 2]/B#20C(x)>>%comentario\nre f*");
        assert_eq!(
            t,
            vec![
                Token::AbreDic,
                Token::Nombre(Nombre::new(b"A")),
                Token::AbreArray,
                Token::Entero(1),
                Token::Entero(2),
                Token::CierraArray,
                Token::Nombre(Nombre::new(b"B C")),
                Token::Cadena(b"x".to_vec()),
                Token::CierraDic,
                Token::Palabra(Palabra::new(b"re")),
                Token::Palabra(Palabra::new(b"f*")),
            ]
        );
    }

    #[test]
    fn cadenas() {
        assert_eq!(tokens(br"(a(b)c\)\n\101\0538)"), vec![Token::Cadena(b"a(b)c)\nA+8".to_vec())]);
        assert_eq!(tokens(b"(l\\\r\nm\r\n)"), vec![Token::Cadena(b"lm\n".to_vec())]);
        assert_eq!(tokens(b"<48 6 5 6c6>"), vec![Token::Cadena(b"Hel`".to_vec())]);
        assert_eq!(tokens(b"<>"), vec![Token::Cadena(vec![])]);
    }

    #[test]
    fn sin_cerrar_no_revienta() {
        assert_eq!(tokens(b"(abc"), vec![Token::Cadena(b"abc".to_vec())]);
        assert_eq!(tokens(b"<ab"), vec![Token::Cadena(vec![0xab])]);
        assert_eq!(tokens(b"/"), vec![Token::Nombre(Nombre::new(b""))]);
    }

    #[test]
    fn token_partido_entre_buferes() {
        // Un origen que da los bytes de uno en uno: ningún token puede depender del búfer.
        struct Goteo<'a>(&'a [u8]);
        impl Origen for Goteo<'_> {
            fn leer(&mut self, buf: &mut [u8]) -> Result<usize, filtros::ErrorFiltro> {
                if self.0.is_empty() || buf.is_empty() {
                    return Ok(0);
                }
                buf[0] = self.0[0];
                self.0 = &self.0[1..];
                Ok(1)
            }
        }
        let mut lx = Lexer::new(Lector::new(Goteo(b"12.5 /Nom (c) re"), 0));
        assert_eq!(lx.token().expect("t"), Token::Real(12.5));
        assert_eq!(lx.token().expect("t"), Token::Nombre(Nombre::new(b"Nom")));
        assert_eq!(lx.token().expect("t"), Token::Cadena(b"c".to_vec()));
        assert_eq!(lx.token().expect("t"), Token::Palabra(Palabra::new(b"re")));
        assert_eq!(lx.token().expect("t"), Token::Fin);
    }
}
