//! Parser de objetos sobre el lexer. Iterativo: los arrays y diccionarios anidados se apilan en
//! una pila explícita con tope, nunca en la pila del sistema.

use filtros::Origen;

use crate::{Dic, Lexer, Nombre, Objeto, Ref, Resultado, Token, error};

/// Profundidad máxima de arrays y diccionarios anidados.
pub const TOPE_ANIDAMIENTO: usize = 1024;
/// Nodos máximos en un solo objeto PDF (evita explosiones de memoria con millones de elementos).
const TOPE_NODOS: usize = 4_000_000;

enum Marco {
    Array(Vec<Objeto>),
    Dic(Dic, Option<Nombre>),
}

/// Capacidad inicial de un diccionario: casi todos caben sin crecer.
const CAPACIDAD_DIC: usize = 8;

pub struct Parser<O: Origen> {
    pub lexer: Lexer<O>,
    /// Hasta dos tokens adelantados (para `n g R`), sin reservar memoria.
    vista: [Option<Token>; 2],
    nvista: usize,
    /// En los content streams no hay referencias: `1 0 R` no se busca.
    pub refs: bool,
}

impl<O: Origen> Parser<O> {
    pub fn new(lexer: Lexer<O>, refs: bool) -> Self {
        Self { lexer, vista: [None, None], nvista: 0, refs }
    }

    pub fn token(&mut self) -> Resultado<Token> {
        if self.nvista == 0 {
            return self.lexer.token();
        }
        let t = self.vista[0].take().expect("vista");
        self.vista[0] = self.vista[1].take();
        self.nvista -= 1;
        Ok(t)
    }

    fn mirar(&mut self, i: usize) -> Resultado<&Token> {
        while self.nvista <= i {
            let t = self.lexer.token()?;
            self.vista[self.nvista] = Some(t);
            self.nvista += 1;
        }
        Ok(self.vista[i].as_ref().expect("vista"))
    }

    /// Devuelve un token a la cabeza de la vista.
    fn devolver(&mut self, t: Token) {
        debug_assert!(self.nvista < 2);
        self.vista[1] = self.vista[0].take();
        self.vista[0] = Some(t);
        self.nvista += 1;
    }

    /// Si hay tokens adelantados (para saber dónde está de verdad el lexer).
    pub fn hay_vista(&self) -> bool {
        self.nvista > 0
    }

    /// Lee un objeto completo.
    pub fn objeto(&mut self) -> Resultado<Objeto> {
        let t = self.token()?;
        self.objeto_desde(t)
    }

    /// Lee un objeto que empieza por el token `t`, ya leído.
    pub fn objeto_desde(&mut self, mut t: Token) -> Resultado<Objeto> {
        let mut pila: Vec<Marco> = Vec::new();
        let mut nodos = 0usize;
        loop {
            let valor: Objeto = match t {
                Token::Fin => {
                    if pila.is_empty() {
                        return Err(error!("fin inesperado: falta un objeto"));
                    }
                    // Sin cerrar: se cierra todo lo abierto con lo que haya.
                    let mut v = cerrar(pila.pop().expect("no vacía"));
                    while let Some(m) = pila.pop() {
                        let mut m = m;
                        meter(&mut m, v);
                        v = cerrar(m);
                    }
                    return Ok(v);
                }
                Token::AbreArray | Token::AbreDic => {
                    if pila.len() >= TOPE_ANIDAMIENTO {
                        return Err(error!("objetos anidados a más de {TOPE_ANIDAMIENTO} niveles"));
                    }
                    nodos += 1;
                    if nodos > TOPE_NODOS {
                        return Err(error!("objeto con más de {TOPE_NODOS} nodos"));
                    }
                    pila.push(if t == Token::AbreArray {
                        Marco::Array(Vec::new())
                    } else {
                        Marco::Dic(Dic(Vec::new()), None)
                    });
                    t = self.token()?;
                    continue;
                }
                Token::CierraArray | Token::CierraDic => match pila.pop() {
                    // Cierre que no corresponde: se cierra lo que esté abierto.
                    Some(m) => cerrar(m),
                    None => {
                        t = self.token()?;
                        continue; // cierre suelto: se ignora
                    }
                },
                Token::Entero(n) => {
                    if self.refs && n >= 0 && n <= u32::MAX as i64 {
                        let es_ref = matches!(self.mirar(0)?, Token::Entero(g) if (0..=65535).contains(g))
                            && matches!(self.mirar(1)?, Token::Palabra(p) if p.es(b"R"));
                        if es_ref {
                            let Token::Entero(g) = self.token()? else { unreachable!() };
                            self.token()?;
                            Objeto::Ref(Ref { num: n as u32, generacion: g as u16 })
                        } else {
                            Objeto::Entero(n)
                        }
                    } else {
                        Objeto::Entero(n)
                    }
                }
                Token::Real(r) => Objeto::Real(r),
                Token::Cadena(s) => Objeto::Cadena(s),
                Token::Nombre(n) => Objeto::Nombre(n),
                Token::Palabra(p) => {
                    if p.es(b"true") {
                        Objeto::Bool(true)
                    } else if p.es(b"false") {
                        Objeto::Bool(false)
                    } else if p.es(b"null") {
                        Objeto::Nulo
                    } else if pila.is_empty() {
                        return Err(error!("se esperaba un objeto y llegó «{}»", String::from_utf8_lossy(p.bytes())));
                    } else if p.es(b"endobj") || p.es(b"stream") || p.es(b"obj") {
                        // Un objeto sin cerrar que se come al siguiente: se cierra aquí.
                        self.devolver(Token::Palabra(p));
                        t = Token::Fin;
                        continue;
                    } else {
                        // Palabra suelta dentro de un array o diccionario: se ignora.
                        t = self.token()?;
                        continue;
                    }
                }
                Token::AbreLlave | Token::CierraLlave => {
                    t = self.token()?;
                    continue;
                }
            };
            match pila.last_mut() {
                None => return Ok(valor),
                Some(m) => {
                    nodos += 1;
                    if nodos > TOPE_NODOS {
                        return Err(error!("objeto con más de {TOPE_NODOS} nodos"));
                    }
                    meter(m, valor);
                }
            }
            t = self.token()?;
        }
    }
}

fn meter(m: &mut Marco, v: Objeto) {
    match m {
        Marco::Array(a) => a.push(v),
        Marco::Dic(d, clave) => match clave.take() {
            Some(k) => {
                if d.0.is_empty() {
                    d.0.reserve(CAPACIDAD_DIC);
                }
                d.insertar(k, v);
            }
            None => {
                if let Objeto::Nombre(n) = v {
                    *clave = Some(n);
                }
                // Una clave que no es un nombre: se descarta.
            }
        },
    }
}

fn cerrar(m: Marco) -> Objeto {
    match m {
        Marco::Array(a) => Objeto::Array(a),
        Marco::Dic(d, _) => Objeto::Dic(d),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Lector;
    use filtros::EnMemoria;

    fn parse(s: &[u8]) -> Objeto {
        Parser::new(Lexer::new(Lector::new(EnMemoria::new(s), 0)), true).objeto().expect("objeto")
    }

    #[test]
    fn diccionario_con_referencias() {
        let o = parse(b"<</Type/Page/Kids[3 0 R 4 0 R]/Count 2/Rotate 90.0/X null/Y true>>");
        let d = o.como_dic().expect("dic");
        assert!(d.tipo().expect("tipo").es(b"Page"));
        let kids = d.get(b"Kids").and_then(Objeto::como_array).expect("kids");
        assert_eq!(kids, &[Objeto::Ref(Ref { num: 3, generacion: 0 }), Objeto::Ref(Ref { num: 4, generacion: 0 })]);
        assert_eq!(d.get(b"Rotate").and_then(Objeto::como_entero), Some(90));
        assert_eq!(d.get(b"X"), Some(&Objeto::Nulo));
        assert_eq!(d.get(b"Y"), Some(&Objeto::Bool(true)));
    }

    #[test]
    fn enteros_que_no_son_referencia() {
        assert_eq!(
            parse(b"[1 2 3 0 R 5]"),
            Objeto::Array(vec![Objeto::Entero(1), Objeto::Entero(2), Objeto::Ref(Ref { num: 3, generacion: 0 }), Objeto::Entero(5)])
        );
    }

    #[test]
    fn anidamiento_hostil_da_error_y_no_desborda() {
        let s = vec![b'['; 100_000];
        let r = Parser::new(Lexer::new(Lector::new(EnMemoria::new(&s), 0)), true).objeto();
        assert!(r.is_err());
    }

    #[test]
    fn sin_cerrar_se_cierra() {
        assert_eq!(parse(b"<</A [1 2"), {
            let mut d = Dic::default();
            d.insertar(Nombre::new(b"A"), Objeto::Array(vec![Objeto::Entero(1), Objeto::Entero(2)]));
            Objeto::Dic(d)
        });
    }
}
