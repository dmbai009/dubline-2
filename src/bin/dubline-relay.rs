use anyhow::Result;
use std::net::TcpListener;
use std::sync::{Arc, atomic::AtomicBool};

fn main() -> Result<()> {
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "0.0.0.0:27851".into());
    let listener = TcpListener::bind(address)?;
    println!("Dubline relay listening at {}", listener.local_addr()?);
    dubline::relay::serve(listener, Arc::new(AtomicBool::new(false)))
}
