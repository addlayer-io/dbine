//! What Faiss doesn't have, each with its reason, as the contract methods
//! answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const DATABASES: &str = "Faiss no tiene bases de datos: la conexión es una carpeta de índices (o un índice).\nOtra carpeta es otra conexión.";
pub const SESSIONS: &str = "Faiss es una biblioteca, no un servidor: no hay sesiones de otros clientes que listar, bloquear ni terminar.";
pub const PROCESSES: &str = "Faiss es una biblioteca, no un servidor: no hay procesos ni consultas de otros clientes que listar o cancelar.";
pub const PROFILER: &str =
    "Faiss es una biblioteca, no un servidor: no hay consultas de otros clientes que registrar.";
pub const MONITOR: &str = "Faiss es una biblioteca, no un servidor: no hay nada en marcha que vigilar.\nLos archivos de cada índice están en sus propiedades y en la revisión de salud.";
pub const USERS: &str = "Faiss no tiene usuarios ni permisos: manda el sistema de archivos, y la conexión puede ser de solo lectura.";
pub const JOBS: &str = "Faiss no tiene tareas programadas: cada comando corre cuando se pide.";
pub const SCHEDULER: &str = "Faiss no tiene un planificador: cada comando corre cuando se pide.";
pub const TRANSACTIONS: &str = "Faiss no tiene transacciones: cada comando escribe el archivo del índice entero.\nPara volver atrás está la copia de seguridad del índice.";
pub const BOUND: &str = "La consola de Faiss recibe los valores en el cuerpo JSON de cada comando: DBine los escribe ahí.";
pub const KEYS: &str = "Faiss guarda índices de vectores, no claves sueltas que buscar.";
pub const EXPLAIN: &str = "Faiss no tiene planes de consulta: una búsqueda recorre el índice como su tipo indica (las listas de un IVF, el grafo de un HNSW, todos los vectores de un Flat).\nLa información del índice (info) dice cuál es.";
pub const DEPENDENCIES: &str = "Ningún objeto de Faiss nombra a otro: un índice es un archivo, sin vistas, rutinas ni claves foráneas.";
pub const FILTERS: &str = "Faiss no filtra por valores: busca por vectores y lee por id.\nLa grilla filtra las filas que cargó.";
pub const SORT: &str = "Faiss no ordena por columnas: una búsqueda ordena por distancia.\nLa grilla ordena las filas que cargó.";
pub const AGGREGATE: &str = "Faiss no agrupa ni suma: DBine agrupa las filas que leyó.";

pub const SETTINGS: &str = "Faiss es un formato de archivo, no un servidor: DBine lee y escribe sus índices por su cuenta, sin la biblioteca de Faiss, así que no hay configuración, versión de biblioteca ni opciones de compilación que comparar, y la conexión es solo una carpeta.\nLo que cada índice tiene para ajustar (nprobe, efSearch, efConstruction) se compara y se iguala con Comparar esquemas.";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}
