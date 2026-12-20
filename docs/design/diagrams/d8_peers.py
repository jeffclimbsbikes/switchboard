import shutil

from dg import D

d = D("8-peers", 1500, 800)

LINK, OLD = "#6366f1", "#94a3b8"

cl = d.box(20, 360, 180, 90, "Chat client", "claude", "claude.ai · desktop · phone", icon="💬")

d.zone(230, 20, 490, 640, "Front door", "sb", "the one switchboard clients talk to")
fd1 = d.box(260, 80, 430, 60, "MCP + dashboard", "sb", "OAuth · one endpoint")
fd2 = d.box(260, 165, 430, 60, "Per-user policy", "sb", "agents · workspaces · session owner")
fd3 = d.box(260, 250, 430, 70, "Federation", "sb", "same interface as the manager · routes each call by host", fill="#eef2ff")
lsm = d.box(260, 360, 200, 90, "SessionManager", "sb", "local sessions")
pc = d.box(490, 360, 200, 90, "PeerClient", "sb", "cached view · liveness", fill="#eef2ff")
la = d.box(260, 480, 200, 60, "Local agents", "muted", "and host agents (old)")

d.zone(1010, 300, 470, 480, "Peer switchboard", "agent", "any other machine, e.g. a lab box")
p1 = d.box(1040, 360, 215, 90, "Peer API adapter", "agent", "/peer/v1 · no shell · no file routes")
p2 = d.box(1040, 480, 215, 70, "SessionManager", "agent", "unchanged")
p3 = d.box(1040, 580, 215, 70, "claude / acp drivers", "agent", "unchanged")
p4 = d.box(1040, 680, 215, 70, "Local agents", "agent", "the real work")
d.box(1285, 480, 170, 270, "Stays local", "reuse", "transcript archive<br>usage probe<br>child-session watcher<br><br>the files are here", fill="#f0fdf4")

ssh = d.box(760, 700, 210, 60, "host (ssh) — deprecated", "muted", "general shell", dashed=True, shadow=False)

d.text(1010, 40, 470, 110,
       "<b>One front door, one switchboard per machine.</b><br>Peer agents show up as the front door's own, tagged with their host. "
       "Policy is enforced at the front door; the peer trusts only its certificate.",
       size=12, color="#312e81")
d.text(1010, 170, 470, 60, "solid: proposed · dashed grey: old path (removed after 2027-03-31)", size=11, color="#64748b")

d.edge(cl, fd1, "", color="#d97757", w=2.5, exit=(1, 0.5), entry=(0, 0.5), pts=[(215, 405), (215, 110)])
d.edge(fd1, fd2, "", color="#6366f1", w=2.5)
d.edge(fd2, fd3, "", color="#6366f1", w=2.5)
d.edge(fd3, lsm, "local", color="#6366f1", w=2.5, exit=(0.25, 1), entry=(0.5, 0))
d.edge(fd3, pc, "peer", color="#6366f1", w=2.5, exit=(0.75, 1), entry=(0.5, 0))
d.edge(lsm, la, "", color="#8b5cf6", w=2)
d.edge(pc, p1, "<b>private link · mutual TLS</b><br>/peer/v1 JSON + SSE events", color=LINK, w=3,
       exit=(1, 0.5), entry=(0, 0.5), start="blockThin", size=12)
d.edge(p1, p2, "", color="#8b5cf6", w=2.5)
d.edge(p2, p3, "", color="#8b5cf6", w=2.5)
d.edge(p3, p4, "", color="#8b5cf6", w=2.5)

d.edge(la, ssh, "", color=OLD, w=2, dashed=True, exit=(0.5, 1), entry=(0, 0.5), pts=[(360, 730)])
d.edge(ssh, p4, "ssh", color=OLD, w=2, dashed=True, exit=(1, 0.5), entry=(0, 0.5))

if shutil.which("drawio"):
    d.save()
else:
    from render_fallback import save
    save(d)
