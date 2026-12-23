"""Copy the shared extension template without disturbing its sessions."""

import os
import time


def create_from_default_template(conn, statement) -> None:
    import psycopg  # noqa: PLC0415

    # The restricted test login inherits untrusted vector from template1;
    # template0 cannot supply it. A concurrent test-login bootstrap briefly
    # connects there, so wait for that session rather than terminating it.
    for attempt in range(5):
        try:
            conn.execute(statement)
            return
        except psycopg.errors.ObjectInUse:
            if attempt == 4:
                raise
            time.sleep(1)


def drop_libpq_redirects() -> None:
    """Forget the two libpq variables that send a connection elsewhere.

    Every connection string of the harness names its server, but libpq still
    fills in what a string leaves out: the numeric address, from PGHOSTADDR or
    from a PGSERVICE file. The modules that make banks call this when they are
    imported, so their own connections and those of the processes they start
    reach the server the string names."""
    for name in ("PGHOSTADDR", "PGSERVICE"):
        os.environ.pop(name, None)
