//! Server and clients run as separate processes, the way they ship.

mod harness;

mod cases {
    mod accounts;
    mod admin;
    mod cli;
    mod homes;
    mod pair;
    mod soak;
    mod sync;
    mod safety;
    mod process;
}
