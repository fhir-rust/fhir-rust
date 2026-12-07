// Nothing here has any business dereferencing a raw pointer: this code
// parses and reshapes untrusted clinical data, and memory safety is the
// property that keeps a malformed resource from becoming a vulnerability.
#![forbid(unsafe_code)]
// See the crate root: the size of `axa::Error` is the library's.
#![allow(clippy::result_large_err)]

#[tokio::main]
async fn main() -> axa::Result<()> {
    fhir_axum::app::run(axa::cli::parse(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_DESCRIPTION"),
    ))
    .await
}
