#!/usr/bin/env python3
"""A tiny GTK4 app for the accessibility check: one entry, one button, a label.

It prints `PRESSED <n> entry=<text>` whenever the button is pressed and
`ACTIVATED entry=<text>` when Return reaches the entry, so a test can tell a
real accessibility action (an Action/EditableText call on the object, or a key
delivered to the focused element) apart from a screenshot with a button drawn
on it. GTK4 is what Omarchy apps use (Nautilus, Text Editor, Settings) and it
exposes an AT-SPI tree without any extra bridge.

Run it with `scripts/verify-ax.sh`; it is not part of the client.
"""
import gi

gi.require_version("Gtk", "4.0")
from gi.repository import Gtk


class Probe(Gtk.Application):
    def __init__(self):
        super().__init__(application_id="org.swoop.probe")
        self.presses = 0

    def do_activate(self):
        w = Gtk.ApplicationWindow(application=self, title="Swoop AX probe")
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        box.set_margin_top(12)
        box.set_margin_bottom(12)
        box.set_margin_start(12)
        box.set_margin_end(12)
        self.entry = Gtk.Entry()
        self.entry.set_placeholder_text("name")
        self.entry.connect("activate", self.on_activate)
        go = Gtk.Button(label="Go")
        go.connect("clicked", self.on_go)
        self.label = Gtk.Label(label="idle")
        box.append(self.entry)
        box.append(go)
        box.append(self.label)
        w.set_child(box)
        w.set_default_size(320, 160)
        w.present()
        print("READY", flush=True)

    def on_activate(self, _entry):
        print(f"ACTIVATED entry={self.entry.get_text()!r}", flush=True)

    def on_go(self, _button):
        self.presses += 1
        print(f"PRESSED {self.presses} entry={self.entry.get_text()!r}", flush=True)
        self.label.set_text(f"pressed {self.presses}")


Probe().run(None)
