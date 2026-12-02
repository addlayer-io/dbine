//! What Chroma's API doesn't offer, each with its reason, as the contract
//! methods answer it (`Error::Unsupported`). Every message is a whole
//! sentence, so the UI translates each one on its own.

use dbine_driver::Error;

pub const EXPLAIN: &str = "Chroma no muestra el plan de una búsqueda: su API no tiene explain.";
pub const BOUND: &str = "Chroma no recibe parámetros aparte del cuerpo JSON: DBine escribe cada valor como un literal JSON en el pedido.";
pub const READ_ONLY: &str = "Chroma no asegura en el servidor que un pedido solo lea: su propio servidor no tiene permisos, y en Chroma Cloud depende de la clave, que DBine no puede comprobar. Cada consulta del asistente o de MCP se aprueba antes de correr.";
pub const SESSIONS: &str =
    "Chroma no tiene sesiones ni bloqueos que mostrar: cada pedido HTTP es independiente.";
pub const TRANSACTIONS: &str =
    "Chroma no tiene transacciones: cada pedido se aplica en el momento y no se puede deshacer.";
pub const USERS: &str = "Chroma no tiene usuarios ni roles que administrar: su propio servidor no pide credenciales, y las claves de API de Chroma Cloud se crean y se revocan en su panel. Lo que alcanza la clave de la conexión se ve en las propiedades de la base.";
pub const PROCESSES: &str = "Chroma no muestra lo que está haciendo: su API no tiene procesos, consultas en curso ni trabajos en segundo plano que listar.";
pub const CANCEL: &str =
    "Chroma no cancela pedidos de otros clientes: su API no tiene consultas en curso que detener.";
pub const PROFILER: &str = "Chroma no muestra los pedidos de otros clientes: no guarda un registro de consultas ni de pedidos lentos.";
pub const JOBS: &str = "Chroma no tiene jobs. Las funciones adjuntas de Chroma Cloud, que procesan los registros nuevos de una colección y escriben otra, no se pueden listar desde su API: se leen de a una con GET /collections/<colección>/functions/<nombre>.";
pub const SCHEDULER: &str = "Chroma no tiene un planificador: no programa tareas.";
pub const ALTER_DATABASE: &str =
    "Chroma no cambia nada de una base de datos: una base solo tiene su nombre, y no se renombra.";
pub const RENAME_DATABASE: &str = "Chroma no renombra bases de datos: creá una base nueva, copiá cada colección (Clonar tabla) y borrá la vieja.";
pub const KEY_RANGE: &str =
    "Chroma no da el menor ni el mayor id de una colección: sus ids son texto.";
pub const BACKUP_LIST: &str = "Chroma no lista los forks de una colección: un fork es una colección más de la base, y la API no dice de cuál salió (solo cuántos tiene, con fork_count).";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_reason_is_a_whole_sentence_about_chroma() {
        for r in [
            super::EXPLAIN,
            super::BOUND,
            super::READ_ONLY,
            super::SESSIONS,
            super::TRANSACTIONS,
            super::USERS,
            super::PROCESSES,
            super::CANCEL,
            super::PROFILER,
            super::JOBS,
            super::SCHEDULER,
            super::ALTER_DATABASE,
            super::RENAME_DATABASE,
            super::KEY_RANGE,
            super::BACKUP_LIST,
        ] {
            assert!(r.starts_with("Chroma "), "{r}");
            assert!(r.ends_with('.'), "{r}");
        }
    }
}
