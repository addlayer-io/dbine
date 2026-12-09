//! What Ahnlich doesn't offer, each with its reason, as the contract
//! methods answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const CREATE_DATABASE: &str = "Ahnlich no tiene bases de datos: sus almacenes viven en esquemas del servidor (DBine muestra una sola base, «default»). Un esquema nuevo se crea con su primer almacén: CREATESTORE <almacén> DIMENSION <n> SCHEMA <esquema>.";
pub const DROP_DATABASE: &str = "Ahnlich no tiene bases de datos que borrar: la única, «default», es el servidor entero. Un esquema se borra con DROPSCHEMA <esquema> y un almacén con DROPSTORE <almacén>.";
pub const EXPLAIN: &str = "Ahnlich no muestra cómo resuelve una búsqueda: su protocolo no tiene explain. GETSTORE dice qué índices tiene cada almacén.";
pub const BOUND: &str = "Ahnlich no recibe parámetros aparte del comando: DBine escribe cada valor en el comando, como lo toma el lenguaje de Ahnlich.";
pub const READ_ONLY: &str = "Ahnlich no asegura en el servidor que un comando solo lea: no tiene modo de solo lectura ni permisos por usuario. Cada consulta del asistente o de MCP se aprueba antes de correr.";

pub const BACKUPS: &str = "Ahnlich no hace backups desde su protocolo: guarda sus datos en disco solo si arranca con --enable-persistence (en el archivo de --persist-location, cada --persistence-interval milisegundos) y los vuelve a cargar al arrancar. Para un backup, copiá ese archivo; DBine también puede copiar los almacenes a otra base o exportarlos.";
pub const JOBS: &str =
    "Ahnlich no tiene tareas programadas ni trabajos en segundo plano que su protocolo muestre.";
pub const SCHEDULER: &str = "Ahnlich no tiene un planificador: no programa tareas.";
pub const PROFILER: &str = "Ahnlich no muestra los comandos de otros clientes: su protocolo no tiene esa llamada. Con --enable-tracing y --otel-endpoint al arrancar, el servidor manda sus trazas a un colector de OpenTelemetry.";
pub const RENAME: &str = "Ahnlich no renombra almacenes: su protocolo no tiene esa llamada. Para cambiarle el nombre a uno, clonalo con el nombre nuevo y borrá el original.";
pub const USERS: &str = "Los usuarios de Ahnlich están en el archivo --auth-config del servidor (cada uno con el hash SHA-256 de su clave), que se lee al arrancar: su protocolo no los lista ni los cambia, y no tiene roles ni permisos, porque cada usuario puede todo.";
pub const DEPENDENCIES: &str = "En Ahnlich nada depende de un almacén: no tiene vistas, alias, claves foráneas ni código que lo nombre.";
pub const SESSIONS: &str = "Ahnlich no permite desconectar a un cliente ni cancelar sus comandos: su protocolo no tiene esa llamada.";
pub const BLOCKING: &str =
    "Ahnlich no informa bloqueos entre clientes: su protocolo no tiene esa llamada.";
pub const ALTER: &str = "La configuración de Ahnlich (el límite de memoria, la persistencia, la autenticación, los clientes que acepta) son opciones de ahnlich-db al arrancar: su protocolo no las cambia.";

pub const SETTINGS: &str = "Ahnlich no cambia su configuración por su protocolo: el límite de memoria (--allocator-size) y lo demás (la persistencia, la autenticación, los clientes que acepta, los modelos del proxy) son opciones de ahnlich-db o ahnlich-ai al arrancar, y se cambian reiniciando el servidor con otro valor.";

pub const KEY_RANGE: &str = "Las claves de Ahnlich son vectores, sin un menor ni un mayor: la sincronización agrupa las entradas por un hash de su vector";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}
