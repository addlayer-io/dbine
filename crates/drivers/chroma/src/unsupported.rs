//! What Chroma's API doesn't offer, each with its reason, as the contract
//! methods answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const EXPLAIN: &str = "Chroma no muestra el plan de una búsqueda: su API no tiene explain.";
pub const BOUND: &str = "Chroma no recibe parámetros aparte del cuerpo JSON: DBine escribe cada valor como un literal JSON en el pedido.";
pub const READ_ONLY: &str = "Chroma no asegura en el servidor que un pedido solo lea: su propio servidor no tiene permisos, y en Chroma Cloud depende de la clave, que DBine no puede comprobar. Cada consulta del asistente o de MCP se aprueba antes de correr.";
pub const SESSIONS: &str =
    "Chroma no tiene sesiones ni bloqueos que mostrar: cada pedido HTTP es independiente.";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}
