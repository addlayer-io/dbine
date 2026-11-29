//! What HelixDB's API doesn't offer, each with its reason, as the contract
//! methods answer it (`Error::Unsupported`).

use dbine_driver::Error;

pub const CREATE_DATABASE: &str = "HelixDB no tiene bases de datos dentro del servidor: cada servidor (o cada base de Helix Cloud, que se crea desde su panel o con helix cloud) guarda un solo grafo. DBine muestra una sola base, «default».";
pub const DROP_DATABASE: &str = "HelixDB no tiene bases de datos que borrar: la única, «default», es el grafo entero del servidor. Las etiquetas desaparecen cuando se borran sus elementos.";

pub fn err<T>(reason: &str) -> dbine_driver::Result<T> {
    Err(Error::Unsupported(reason.into()))
}
