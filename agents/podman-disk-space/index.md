## Podman disk space

All projects share one Podman VM. When its disk fills, every build fails.

Leave nothing behind:
- Run throwaway containers with `podman run --rm`.
- Remove containers you started with `podman rm -f -v NAME`. Without `-v`,
  the anonymous volume stays behind.
- Give test databases `--tmpfs /var/lib/postgresql` (PostgreSQL 18 and later),
  so nothing is written to disk.
- In scripts, clean up on failure too:
  `trap 'podman rm -f -v "$name" >/dev/null 2>&1 || true' EXIT INT TERM`
- Stop test stacks you started with `podman compose down -v`. This also deletes
  the stack's named volumes, so never use it on a stack whose data matters.
- Put any data you want to keep in a named volume.

Free space:
- After container work, run `podman image prune -f` (untagged images only) and
  `podman volume prune -f` (unused anonymous volumes only).
- Before a large build, check usage:
  `podman info --format '{{.Store.GraphRootUsed}} of {{.Store.GraphRootAllocated}} bytes'`
- If it is over 80% full, tell me.

Ask me first:
- `podman system prune`, `podman system reset`, `podman machine rm`
- `podman image prune -a`, `podman volume prune --all`
- removing a container or volume you did not create

Two things to weigh:
- podman volume prune -f deletes data for good. If you ever remove a database container that had no named volume and expect its data later, leave that command out. It's also the cleanup I asked you about above, which I haven't run.
- These are instructions, not a guarantee. An agent can miss them, and a killed script may skip its cleanup. If you want it to happen regardless, I can set up a daily scheduled job on your Mac that runs the two prune commands.
