//! Paralelismo sin depender de hilos del sistema: el núcleo pide trabajo a un [`Ejecutor`], que
//! en nativo reparte entre hilos y en WebAssembly puede ir en secuencia.

/// Reparte tareas independientes.
pub trait Ejecutor: Send + Sync {
    /// Cuántas tareas pueden ir a la vez (1 si es secuencial).
    fn hilos(&self) -> usize;
    /// Llama a `f(i)` para cada `i` en `0..n`, quizá en paralelo, y vuelve cuando han terminado
    /// todas.
    fn para_cada(&self, n: usize, f: &(dyn Fn(usize) + Sync));
    /// Llama a `f`, que va a repartir varias veces: quien use hilos puede tenerlos listos mientras dure.
    fn con_equipo(&self, f: &mut dyn FnMut()) {
        f();
    }
}

/// Todo en el hilo que llama.
pub struct Secuencial;

impl Ejecutor for Secuencial {
    fn hilos(&self) -> usize {
        1
    }
    fn para_cada(&self, n: usize, f: &(dyn Fn(usize) + Sync)) {
        for i in 0..n {
            f(i);
        }
    }
}
