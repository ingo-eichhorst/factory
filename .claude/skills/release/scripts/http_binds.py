#!/usr/bin/env python3
"""The addresses of an instance's `http` interfaces, and nothing else in its
config.

    http_binds.py release      <config> 127.0.0.1|<lan-ip> <port>
    http_binds.py lan          <config> <port>
    http_binds.py rebind       <config> <old-ip> <new-ip>
    http_binds.py has-loopback <config> <port>

`release` makes sure there is a loopback entry on <port>, which is the one
Tailscale Serve proxies to. With a LAN address it also puts the LAN entry on
<lan-ip>:<port>; with 127.0.0.1 it takes the LAN entry out, if there is one.
`lan` prints the address the environment has on the LAN, and nothing for one
that is loopback only. `rebind` moves the entries on <old-ip> to <new-ip>,
ports kept, and touches no other. `has-loopback` answers with its exit status.

The file is edited by line rather than parsed and written back: it is
somebody's config, comments included, and macOS ships no YAML module. Only the
`daemon: interfaces:` list is looked at, because `kind: http` is also how an
environment's health check is spelled. What cannot be edited safely is an
error, with the file left as it was.
"""

import ipaddress
import pathlib
import re
import sys

LOOPBACK = "127.0.0.1"
DEFAULT_BIND = "127.0.0.1:8787"  # factory-infrastructure's DEFAULT_HTTP_BIND
SERVE_NOTE = "             # loopback: Tailscale Serve proxies to this one"
VALUE = r"""(?P<value>"[^"]*"|'[^']*'|[^\s#]\S*)?(?P<tail>\s*(?:\#.*)?)$"""


def fail(message):
    raise SystemExit("error: %s" % message)


def indent_of(line):
    return len(line) - len(line.lstrip(" "))


def is_content(line):
    return bool(line.strip()) and not line.lstrip().startswith("#")


def field(line, key):
    """`key: value  # comment`, with or without the list dash before it."""
    return re.match(r"(?P<head>\s*(?:-\s+)?%s:\s*)%s" % (key, VALUE), line)


class Http:
    """One `http` entry: where its lines are, and where it listens."""

    def __init__(self, lines, start, end):
        self.start, self.end, self.bind_line = start, end, None
        self.bind = DEFAULT_BIND
        for i in range(start, end):
            match = field(lines[i], "bind")
            if match and match["value"]:
                self.bind_line, self.bind = i, match["value"].strip("\"'")
        host, _, self.port = self.bind.rpartition(":")
        self.host = host.strip("[]")

    @property
    def is_loopback(self):
        try:
            return ipaddress.ip_address(self.host).is_loopback
        except ValueError:
            return self.host == "localhost"

    def serves_loopback(self, port):
        return self.host in (LOOPBACK, "localhost") and self.port == port

    def move(self, lines, bind):
        """Rewrites the bind in place. An entry without one gets a line, which
        moves every line below it: re-read the entries afterwards."""
        if self.bind_line is None:
            first = lines[self.start]
            column = len(first) - len(first.lstrip(" -"))
            lines.insert(self.start + 1, "%sbind: %s" % (" " * column, bind))
        elif self.bind != bind:
            match = field(lines[self.bind_line], "bind")
            lines[self.bind_line] = match["head"] + bind + match["tail"]


def interface_items(lines):
    """The (start, end) lines of every item under `daemon: interfaces:`."""
    key = None
    in_daemon, child = False, None
    for i, line in enumerate(lines):
        if not is_content(line):
            continue
        indent = indent_of(line)
        if indent == 0:
            in_daemon, child = line.startswith("daemon:"), None
        elif in_daemon:
            child = indent if child is None else child
            if indent == child and re.match(r"\s*interfaces:\s*(#.*)?$", line):
                key = i
                break
    if key is None:
        fail("no `daemon: interfaces:` list, one item per line, to put an http entry in")

    items, dash = [], None
    for i in range(key + 1, len(lines)):
        line = lines[i]
        if not is_content(line):
            continue
        indent = indent_of(line)
        if dash is None:
            if not line.lstrip().startswith("- ") or indent < indent_of(lines[key]):
                break
            dash = indent
        if indent < dash or (indent == dash and not line.lstrip().startswith("- ")):
            break
        if indent == dash:
            items.append([i, i + 1])
        else:
            items[-1][1] = i + 1
    if not items:
        fail("`daemon: interfaces:` has no items, one per line")
    return items


def http_entries(lines):
    entries = []
    for start, end in interface_items(lines):
        if re.match(r"\s*-\s+\{.*\bkind:\s*[\"']?http\b", lines[start]):
            fail("line %d: write this http interface over several lines, so its bind can be set" % (start + 1))
        kinds = [field(line, "kind") for line in lines[start:end]]
        if any(k and (k["value"] or "").strip("\"'") == "http" for k in kinds):
            entries.append(Http(lines, start, end))
    return entries


def insert_entry(lines, at, indent, bind, comment=""):
    # The comment stays on the `kind` line: copies of release.sh from before
    # the loopback entry set the LAN bind on every bare `- kind: http` line.
    lines[at:at] = ["%s- kind: http%s" % (" " * indent, comment), "%s  bind: %s" % (" " * indent, bind)]


def lan_entries(entries, port):
    """The entries that put this environment on the LAN: none for one that is
    loopback only. An entry on another port is somebody's own, unless nothing
    is on this port yet: then it is what the environment had before."""
    outward = [e for e in entries if not e.is_loopback]
    here = [e for e in outward if e.port == port]
    if here or any(e.serves_loopback(port) for e in entries):
        return here
    return outward[:1]


def release_on_loopback(lines, port):
    bind = "%s:%s" % (LOOPBACK, port)
    entries = http_entries(lines)
    lan = lan_entries(entries, port)
    ports = [port] + [e.port for e in lan]
    ours = next((e for p in ports for e in entries if e.serves_loopback(p)), None)
    # Without one, the LAN entry or the one `init` wrote becomes it.
    ours = ours or (lan or entries or [None])[0]
    if ours is None:
        items = interface_items(lines)
        insert_entry(lines, items[-1][1], indent_of(lines[items[0][0]]), bind, SERVE_NOTE)
        return
    gone = [i for i, e in enumerate(entries) if e in lan and e is not ours]
    ours.move(lines, bind)
    entries = http_entries(lines)
    for i in reversed(gone):
        del lines[entries[i].start:entries[i].end]


def release_on_lan(lines, lan, port):
    bind = "%s:%s" % (lan, port)
    entries = http_entries(lines)
    entry = next(iter(lan_entries(entries, port)), None)
    if entry is None and entries and not any(e.serves_loopback(port) for e in entries):
        # `init` writes a loopback entry on the default port. That one becomes
        # the LAN entry, but never the one Serve uses.
        entry = entries[0]
    if entry is None:
        items = interface_items(lines)
        at = entries[0].start if entries else items[-1][1]
        insert_entry(lines, at, indent_of(lines[items[0][0]]), bind)
        old_port = port
    else:
        old_port = entry.port
        entry.move(lines, bind)

    entries = http_entries(lines)
    # A loopback entry on the port the environment had before moves with it.
    # Any other one is somebody's own.
    ours = next((e for p in (port, old_port) for e in entries if e.serves_loopback(p)), None)
    if ours is not None:
        ours.move(lines, "%s:%s" % (LOOPBACK, port))
    else:
        lan_now = next(e for e in entries if e.bind == bind)
        insert_entry(lines, lan_now.end, indent_of(lines[lan_now.start]), "%s:%s" % (LOOPBACK, port), SERVE_NOTE)


def rebind(lines, old, new):
    entries = http_entries(lines)
    moved = [e for e in entries if e.host == old]
    if not moved and not any(e.host == new for e in entries):
        fail("no http interface listens on %s (found %s)"
             % (old, ", ".join(e.bind for e in entries) or "none"))
    for entry in moved:
        entry.move(lines, "%s:%s" % (new, entry.port))


def main(argv):
    if len(argv) not in (3, 4):
        raise SystemExit(__doc__)
    command, config, args = argv[0], pathlib.Path(argv[1]), argv[2:]
    text = config.read_text()
    lines = text.split("\n")

    if command == "has-loopback" and len(args) == 1:
        raise SystemExit(0 if any(e.serves_loopback(args[0]) for e in http_entries(lines)) else 1)
    if command == "lan" and len(args) == 1:
        for entry in lan_entries(http_entries(lines), args[0])[:1]:
            print(entry.host)
        return
    if command == "release" and len(args) == 2:
        if args[0] == LOOPBACK:
            release_on_loopback(lines, args[1])
        else:
            release_on_lan(lines, *args)
    elif command == "rebind" and len(args) == 2:
        rebind(lines, *args)
    else:
        raise SystemExit(__doc__)

    # The daemon exits when an interface cannot bind, so two on one address is
    # an instance that does not start.
    binds = [e.bind for e in http_entries(lines)]
    twice = sorted({b for b in binds if binds.count(b) > 1})
    if twice:
        fail("%s would have two http interfaces on %s; remove one" % (config, ", ".join(twice)))
    changed = "\n".join(lines)
    if changed != text:
        config.write_text(changed)


if __name__ == "__main__":
    main(sys.argv[1:])
