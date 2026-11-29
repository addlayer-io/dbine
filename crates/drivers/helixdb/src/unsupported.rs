//! What HelixDB's API doesn't offer, each with its reason, as the contract
//! methods answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const CREATE_DATABASE: &str = "HelixDB no tiene bases de datos dentro del servidor: cada servidor (o cada base de Helix Cloud, que se crea desde su panel o con helix cloud) guarda un solo grafo. DBine muestra una sola base, «default».";
pub const DROP_DATABASE: &str = "HelixDB no tiene bases de datos que borrar: la única, «default», es el grafo entero del servidor. Las etiquetas desaparecen cuando se borran sus elementos.";

pub const KEY_RANGE: &str = "HelixDB sincroniza por un hash de la clave: agrupar por rangos necesitaría leer toda la etiqueta para conocer el menor y el mayor valor.";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}

pub const TRANSACTIONS: &str = "HelixDB no tiene transacciones manuales: cada consulta nativa, sentencia Cypher o sentencia SQL es una transacción que se confirma sola.";
pub const ALTER_DATABASE: &str = "HelixDB no cambia su configuración por la API: se configura con variables de entorno al arrancar (HELIX_DATA_DIR, S3_BUCKET, los límites de memoria y de caché).";
pub const SESSIONS: &str =
    "HelixDB no tiene sesiones ni bloqueos: cada petición HTTP es independiente.";
pub const USERS: &str = "HelixDB no tiene usuarios ni roles: un servidor local no pide autenticación, y Helix Cloud da claves de API de lectura o de lectura y escritura desde su panel.";
pub const PROCESSES: &str = "HelixDB no lista lo que está corriendo: su API no muestra las consultas en curso, y la construcción de un índice se consulta solo con el id de operación que devolvió create_index (get_index_operation).";
pub const CANCEL: &str = "HelixDB no cancela una consulta desde otra petición: DBine la corta al cerrar la conexión, y el servidor corta Cypher y SQL a los 30 segundos.";
pub const JOBS: &str = "HelixDB no tiene trabajos programados: la construcción de cada índice corre sola y se sigue con get_index_operation.";
pub const SCHEDULER: &str = "HelixDB no tiene un planificador: no programa tareas.";
pub const PROFILER: &str = "HelixDB no registra las consultas que corren: su diagnóstico (GET /v2/diagnostics) muestra las consultas recientes que necesitan un índice o leen sin límite, y eso está en la salud del servidor.";
pub const BACKUPS: &str = "HelixDB no hace backups por su API: los datos viven en el almacenamiento que se le configura (disco local, S3, GCS o Azure), y se respaldan copiando ese almacenamiento con el servidor detenido o con las instantáneas del proveedor.";
pub const RENAME: &str = "HelixDB fija la etiqueta de cada nodo y de cada arista al crearlo, y ninguna operación la cambia: para renombrar una etiqueta hay que crear elementos nuevos con la otra y borrar los originales.";
pub const KEYS: &str =
    "HelixDB no es un motor de claves: el explorador lista etiquetas de nodos y de aristas.";
pub const SCHEMAS: &str =
    "HelixDB no tiene esquemas: las etiquetas viven directamente en el grafo.";
pub const INDEX_TOGGLE: &str =
    "HelixDB no desactiva un índice: se crea, se borra, o se reintenta o aborta su construcción.";
pub const BOUND_REQUEST: &str = "Una petición HTTP de HelixDB no recibe parámetros aparte de su JSON: DBine escribe cada valor como literal.";
pub const EXPLAIN_NATIVE: &str = "HelixDB explica solo las sentencias Cypher y SQL: una consulta nativa no tiene plan en su API.";
pub const NO_CYPHER: &str = "Este servidor de HelixDB no tiene Cypher ni SQL (llegaron con la imagen v0.0.13), y sin ellos no explica ni recibe parámetros.";
pub const CLOUD_DIAGNOSTICS: &str = "Un gateway de Helix Cloud no da el estado ni el diagnóstico del servidor (GET /healthz, GET /v2/diagnostics): el panel de Helix Cloud los muestra.";
pub const READ_ONLY_STATEMENT: &str = "HelixDB no corre una sentencia Cypher o SQL dentro de una lectura que el servidor asegure: la lee como lectura o escritura por su plan, pero no la encierra en una transacción de solo lectura. Su lectura se aprueba antes de correr; las consultas nativas de lectura (request_type read) sí las asegura el servidor.";
pub const READ_ONLY_QUERY_STRING: &str = "HelixDB asegura una lectura nativa enviada a POST /v2/query sin parámetros en la ruta: DBine no sabe qué cambian esos parámetros, así que esa lectura se aprueba antes de correr.";
pub const AGGREGATE: &str = "HelixDB no agrupa en el servidor el resultado de cualquier consulta: Cypher no tiene subconsultas que la envuelvan, y una consulta nativa no se puede envolver. El gráfico se arma con las filas cargadas.";
