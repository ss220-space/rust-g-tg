#define RUST_G world.GetConfig("env", "RUST_G")
#include "rust_g.dm"

/world/New()
    for(var/func in typesof(/test/proc))
        log << "[func] [copytext("------------------------------------------------------------------------", length("[func]"))]"
        call(new /test, func)()
    // probe: stop the job pools before the library is unloaded
    RUSTG_CALL(RUST_G, "shutdown_http_client")()
    sleep(10)
    del src
