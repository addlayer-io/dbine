//! What Milvus's API doesn't offer, each with its reason, as the contract
//! methods answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const EXPLAIN: &str =
    "Milvus no muestra el plan de una consulta ni de una búsqueda: su API no tiene explain.";
pub const BOUND: &str = "Milvus no recibe parámetros aparte del cuerpo JSON: DBine escribe cada valor como un literal en el pedido.";
pub const READ_ONLY: &str = "Milvus no asegura en el servidor que un pedido solo lea: depende de los privilegios del usuario o de la clave, que DBine no puede comprobar. Cada consulta del asistente o de MCP se aprueba antes de correr.";

pub const KEY_RANGE: &str = "Milvus no da la menor ni la mayor clave de una colección sin leer todas sus entidades: la sincronización agrupa por un hash de la clave.";

pub const LOGINS: &str = "Milvus no separa logins de usuarios: cada usuario del servidor entra con su contraseña y sus roles valen en todas las bases.";

pub const SCHEDULER: &str = "Milvus no tiene un planificador: no programa tareas. Sus compactaciones, flush y construcciones de índices corren solas y se ven como jobs del servidor.";

pub const SESSIONS: &str = "Milvus no tiene sesiones que terminar ni bloqueos: cada pedido es independiente. Los clientes conectados se ven en los procesos.";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}
