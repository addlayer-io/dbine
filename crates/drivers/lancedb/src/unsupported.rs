//! What LanceDB doesn't have, each with its reason, as the contract methods
//! answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const SESSIONS: &str = "LanceDB es una base embebida (o un servicio, en LanceDB Cloud y Enterprise): no hay sesiones de otros clientes que listar, bloquear ni terminar desde DBine.";
pub const PROCESSES: &str = "LanceDB es una base embebida: no hay un servidor con procesos ni consultas de otros clientes que listar o cancelar.";
pub const PROFILER: &str = "LanceDB es una base embebida: no hay un servidor que registre las consultas de otros clientes. El plan de una consulta propia se ve con «Explicar».";
pub const USERS: &str = "LanceDB no tiene usuarios ni permisos: en una carpeta manda el sistema de archivos, en un bucket las credenciales de almacenamiento, y en LanceDB Cloud y Enterprise la clave de API.";
pub const SCHEDULER: &str = "LanceDB no tiene un planificador: el mantenimiento de cada tabla corre cuando se pide (sus jobs) y la limpieza automática de versiones viejas es la de Lance.";
pub const TRANSACTIONS: &str = "LanceDB no tiene transacciones: cada sentencia hace su propia versión de la tabla. Para volver atrás: RESTORE TABLE <tabla> TO VERSION <n>.";
pub const BOUND: &str = "La consola de LanceDB recibe los valores en el texto de la sentencia: DBine los escribe como literales.";
pub const KEYS: &str = "LanceDB guarda tablas, no claves sueltas que buscar.";
pub const STOP_JOB: &str = "LanceDB no detiene una optimización en curso: termina antes de volver.";
pub const JOB_STEPS: &str =
    "Los jobs de LanceDB son una sola sentencia OPTIMIZE: no tienen pasos por los que empezar.";
pub const JOB_HISTORY: &str = "El historial de los jobs de LanceDB son las versiones de la tabla: se borra con la limpieza de versiones viejas (OPTIMIZE … PRUNE), no aparte.";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}
