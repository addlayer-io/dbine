//! What Qdrant's API doesn't offer, each with its reason, as the contract
//! methods answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const CREATE_DATABASE: &str = "Qdrant no tiene bases de datos: sus colecciones viven directamente en el servidor (DBine muestra una sola base, «default»). Una colección se crea con PUT /collections/<colección>.";
pub const DROP_DATABASE: &str = "Qdrant no tiene bases de datos que borrar: la única, «default», es el servidor entero. Las colecciones se borran una por una con DELETE /collections/<colección>.";
pub const EXPLAIN: &str = "Qdrant no muestra el plan de una búsqueda: su API no tiene explain. El tiempo de cada pedido está en el Monitor y en el profiler.";
pub const BOUND: &str = "Qdrant no recibe parámetros aparte del cuerpo JSON: DBine escribe cada valor como un literal JSON en el pedido.";
pub const READ_ONLY: &str = "Qdrant no asegura en el servidor que un pedido solo lea: depende de la clave de la conexión, que DBine no puede comprobar. Cada consulta del asistente o de MCP se aprueba antes de correr.";
pub const USERS: &str = "Qdrant no tiene usuarios ni roles en el servidor: el acceso se da con las claves de API de su configuración (service.api_key, service.read_only_api_key) o con JWT firmados con la clave de administración, que el servidor no guarda ni lista.";
pub const SESSIONS: &str =
    "Qdrant no tiene sesiones ni bloqueos: cada pedido HTTP es independiente.";
pub const SCHEDULER: &str = "Qdrant no tiene un planificador: no programa tareas. Sus optimizaciones corren solas y se ven como jobs del servidor.";
pub const STOP_JOB: &str = "Qdrant no permite detener una optimización en curso desde la API; deshabilitar el optimizador evita las siguientes.";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}
