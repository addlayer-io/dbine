//! What Ahnlich doesn't offer, each with its reason, as the contract
//! methods answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const CREATE_DATABASE: &str = "Ahnlich no tiene bases de datos: sus almacenes viven en esquemas del servidor (DBine muestra una sola base, «default»). Un esquema nuevo se crea con su primer almacén: CREATESTORE <almacén> DIMENSION <n> SCHEMA <esquema>.";
pub const DROP_DATABASE: &str = "Ahnlich no tiene bases de datos que borrar: la única, «default», es el servidor entero. Un esquema se borra con DROPSCHEMA <esquema> y un almacén con DROPSTORE <almacén>.";
pub const EXPLAIN: &str = "Ahnlich no muestra cómo resuelve una búsqueda: su protocolo no tiene explain. GETSTORE dice qué índices tiene cada almacén.";
pub const BOUND: &str = "Ahnlich no recibe parámetros aparte del comando: DBine escribe cada valor en el comando, como lo toma el lenguaje de Ahnlich.";
pub const READ_ONLY: &str = "Ahnlich no asegura en el servidor que un comando solo lea: no tiene modo de solo lectura ni permisos por usuario. Cada consulta del asistente o de MCP se aprueba antes de correr.";

pub const KEY_RANGE: &str = "Las claves de Ahnlich son vectores, sin un menor ni un mayor: la sincronización agrupa las entradas por un hash de su vector";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}
