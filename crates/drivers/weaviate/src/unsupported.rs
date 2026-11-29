//! What Weaviate's API doesn't offer, each with its reason, as the contract
//! methods answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const CREATE_DATABASE: &str = "Weaviate no tiene bases de datos: sus colecciones viven directamente en el servidor (DBine muestra una sola base, «default»). Una colección se crea con POST /v1/schema.";
pub const DROP_DATABASE: &str = "Weaviate no tiene bases de datos que borrar: la única, «default», es el servidor entero. Las colecciones se borran una por una con DELETE /v1/schema/<colección>.";
pub const ALTER_DATABASE: &str = "Weaviate no cambia su configuración desde la API: se fija con las variables de entorno del servidor al arrancarlo. Las propiedades que muestra DBine son de solo lectura.";
pub const EXPLAIN: &str = "Weaviate no muestra el plan de una búsqueda: su API no tiene explain. En una búsqueda híbrida o BM25, _additional { explainScore } dice de dónde sale cada puntaje.";
pub const BOUND: &str = "Weaviate no recibe parámetros aparte de la consulta: DBine escribe cada valor como un literal en el GraphQL o en el JSON de la petición.";
pub const TRANSACTIONS: &str = "Weaviate no tiene transacciones: cada petición se aplica al llegar, y un lote que falla a medias conserva lo que escribió.";
pub const SESSIONS: &str =
    "Weaviate no tiene sesiones ni bloqueos: cada petición HTTP es independiente.";
pub const PROCESSES: &str = "Weaviate no lista las peticiones que está atendiendo ni permite cancelarlas: lo que corre por su cuenta (backups, la cola de indexación) se ve en el Monitor y en Backups.";
pub const JOBS: &str = "Weaviate no tiene jobs del servidor: no programa tareas. La indexación asíncrona y la limpieza de borrados corren solas y se ven en el Monitor.";
pub const SCHEDULER: &str = "Weaviate no tiene un planificador: no programa tareas.";
pub const PROFILER: &str = "Weaviate no deja ver las consultas de otros clientes: no guarda un registro de las consultas lentas. Sus tiempos por tipo de consulta están en el Monitor, con el puerto de métricas.";
pub const LOGINS: &str = "Weaviate no tiene logins aparte de sus usuarios: los usuarios de las claves de API de la configuración y los de OIDC no se listan desde la API.";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}
