# Offloaded agents run isolated

CodeWhale has no command sandbox on the development machine. It therefore gets either no
tools at all (planning, review) or a container with only its own git worktree
(implementation). It never merges. Its work passes the same gates as any other change.
