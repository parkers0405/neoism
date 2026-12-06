//! Focused loopback smoke. No server library, store, or checkpoint is linked.

mod credential_free {
    // Keep the fixture a child of the real transport so it can exercise the
    // private conditional call without widening the server's dispatch API.
    include!("../../src/mcp_transport/credential_free.rs");

    mod fixture {
        include!("../../src/mcp_transport/credential_free_admission_tests.rs");
    }

    #[cfg(unix)]
    pub(super) mod persistent {
        include!("persistent.rs");
    }

    pub(super) async fn smoke() {
        fixture::run_cooperative_admission_cases().await;
        fixture::run_cooperative_reattach_cases().await;
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    #[cfg(unix)]
    if std::env::args().nth(1).as_deref() == Some("--persistent-fixture") {
        credential_free::persistent::run().await.unwrap();
        return;
    }
    credential_free::smoke().await;
    println!("cooperative detached MCP admission smoke passed");
}
