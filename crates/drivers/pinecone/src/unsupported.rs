//! What Pinecone's API doesn't offer, each with its reason, as the contract
//! methods answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const EXPLAIN: &str = "Pinecone no muestra el plan de una búsqueda: su API no tiene explain. Lo que leyó cada búsqueda está en su respuesta (usage, readUnits).";
pub const BOUND: &str = "Pinecone no recibe parámetros aparte del cuerpo JSON: DBine escribe cada valor como un literal JSON en el pedido.";
pub const READ_ONLY: &str = "Pinecone no asegura en el servidor que un pedido solo lea: depende de los permisos de la clave de API, que DBine no puede consultar. Cada consulta del asistente o de MCP se aprueba antes de correr.";
pub const USERS: &str = "Pinecone no tiene usuarios ni roles en sus índices: el acceso se da con las claves de API de cada proyecto. Las claves y sus roles se administran con la Admin API de Pinecone, que pide el token OAuth de una cuenta de servicio, no una clave de API.";
pub const SESSIONS: &str =
    "Pinecone no tiene sesiones ni bloqueos: cada pedido HTTP es independiente.";
pub const SCHEDULER: &str = "Pinecone no tiene un planificador que se administre: sus backups programados, importaciones y restauraciones se ven como jobs del servidor.";
pub const PROFILER: &str = "Pinecone no guarda los pedidos que recibe para leerlos desde su API: la cantidad y la duración de las búsquedas y escrituras están en las métricas de Prometheus del proyecto.";
pub const INDEX_USAGE: &str = "Pinecone no cuenta cuántas veces se usa cada índice ni cada campo de la metadata: su API no tiene esos contadores (los totales del proyecto están en sus métricas de Prometheus).";
pub const ALTER_DATABASE: &str =
    "Pinecone no cambia un namespace después de crearlo: no tiene propiedades que modificar.";
/// "Comparar configuración": nothing at the project's level to read or set.
pub const SETTINGS: &str = "Pinecone es un servicio administrado sin configuración de servidor que su API muestre con una clave de API: lo del proyecto (cuotas de pods, cifrado con CMEK) está en la consola y en la Admin API, que pide el token OAuth de una cuenta de servicio, y lo de cada índice (despliegue, pods, réplicas, capacidad de lectura, protección contra borrado, etiquetas, modelo) se compara y se iguala con Comparar esquemas.";
pub const CREATE_DATABASE_SCRIPT: &str = "DBine crea el namespace en cada índice serverless del proyecto con POST /indexes/<índice>/namespaces y {\"name\": …}, un pedido por índice: el script depende de los índices que haya.";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}
