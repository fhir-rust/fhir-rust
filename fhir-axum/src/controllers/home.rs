use axa::prelude::*;

use crate::views::home::HomeResponse;

#[debug_handler]
async fn current() -> Result<Response> {
    format::json(HomeResponse::new("fhir-axum"))
}

pub fn routes() -> Routes {
    Routes::new().prefix("/api").add("/", get(current))
}
