# unified-input

Share a keyboard, mouse and clipboard between two computers running macOS
or Linux on Wayland. Move either pointer through the shared edge to control
the other computer with that mouse and keyboard. Cross back to return.
Release held keys and mouse buttons before switching.

## macOS menu bar app

Build on macOS 14 or later with Rust and the Swift 6 toolchain from Xcode.

```sh
./macOS/build.sh
open "target/release/Unified Input.app"
```

The app bundles its own copy of the sharing command. Stop any running CLI
instance first. If Unified Input needs permission to control this Mac, choose
**Open System Settings…**. On macOS 27.3 and later, follow the guide beside
**System & App Protection Override**. Choose **Override System Protections**
because **Choose Apps** limits input control to individual apps. Unified Input
returns automatically when you grant access.

If you already paired these computers, just turn on **Input Sharing**.
Otherwise choose **Pair Computer…** on the Mac and start pairing
on the other computer. Choose **Show Code**, select the edge facing the
other computer and enter the code there, or choose **Enter Code** on this Mac.

Allow local network access when prompted. Enable sharing on both computers.
Switching it off stops the local helper and leaves the menu available.
Each launch starts with sharing off. The local build is ad hoc signed, so
macOS may ask you to grant access again after rebuilding.

Open **Arrange Displays…** on either Mac. Drag the paired desktop to
match your desk, or use the arrow keys for fine adjustments. On a Mac with
multiple displays, click a display with a free edge facing the other Mac
to limit crossing to that display. The screens on each Mac move as a group.

The blue lines mark the crossing. **Use full edge** maps the entire selected
edges proportionally. Turn it off to cross only where they overlap. **Done**
briefly reconnects sharing and syncs the arrangement. **Reset to Pairing**
restores the original sides and full desktop edges on both computers.

On macOS the pointer hides on the computer you leave. Move its mouse or
trackpad to bring it back. Update both Macs so switching physical mice also
hides the old pointer. Background hiding uses an undocumented WindowServer
property. If unavailable, input still works but both cursors may remain visible.

Older versions without display selection still share whole desktop edges.

Run `./macOS/test.sh` to test the app against two temporary identities
on loopback with simulated desktops.

## Release for Apple Silicon

Run **Release** manually on `main` to test the full build and notarization
without publishing. The workflow signs the helper and app with Developer ID,
staples Apple's ticket to the app, and checks a fresh extraction with
Gatekeeper. Download the verified ZIP and SHA-256 checksum from the run.

To publish, update the package version in `Cargo.toml` and `Cargo.lock`,
push the tested commit, then push a matching `vX.Y.Z` tag. Only a tag push
creates a GitHub Release.

Keep the Apple credentials in the GitHub Actions `release` environment.
Restrict deployments to the `main` branch and `v*` tags. The signing step in
[the workflow](.github/workflows/release.yml) lists the required secrets.

## Pair from the command line

Install the same version on both computers with `cargo install --locked --path .`.
Use the same IPv4 network with multicast DNS (UDP 5353) and direct TCP
connections allowed.

1. Run `unified-input pair` on both computers.
2. On either computer, press Return and move the pointer to the middle of
   the screen edge facing the other computer.
3. Enter the six-digit code on the other computer within two minutes.
   Check that both terminals report success.

Only share the code with the computer you trust. Each invitation accepts one
connection. If pairing fails, start again on both computers. Pairing again
replaces the saved peer and screen position.

## Adjust the display position from the command line

By default, the full edges line up proportionally. To put A to the left
of B with A’s top halfway down B, stop sharing on **B** and run this there.

```sh
unified-input position left 50%
```

Start sharing again. Both computers use the saved position. The pointer
crosses only where the desktops overlap and keeps its height across the
boundary. Each computer’s displays count as one desktop.

- For `left` or `right`, positive offsets move the other desktop down.
  For `top` or `bottom`, positive offsets move it right.
- Use logical pixels (e.g. `position top -120` moves the upper desktop
  120 pixels left) or a whole percentage of this desktop’s edge from
  `-99%` to `99%`. Percentages adjust when the desktop changes size.
- `position left 0` aligns the tops. `position left` uses the full edges.

Run `unified-input position` to see the saved arrangement. Keep some overlap
or pointer sharing pauses. Run `unified-input position reset` on either
computer to restore the original pairing. Changes sync when both computers
reconnect. If both edit offline, the higher revision wins, with ties broken
by the original pairing sides.

## Start sharing from the command line

Run `unified-input` on both computers. They find each other automatically
through `_unified-input._tcp.local.` and reconnect after a disconnect.
Stop with Ctrl-C.

- **macOS** — If access is missing, allow your terminal app to control this Mac
  in **Privacy & Security**, then run the command again.
- **Wayland** — Approve the desktop portal prompts. Each Wayland host uses both Input Capture
  and Remote Desktop with EIS and absolute pointer regions. The Clipboard
  portal runs on the Remote Desktop session. A warning indicates when clipboard access is unavailable.

Keys follow the receiving computer's keyboard layout. For matching characters,
select matching layouts on both computers. Command corresponds to Super and
Option to Alt.

While connected, new clipboard copies travel both ways over the same mutually
authenticated TLS 1.3 connection, even when the pointer stays on one computer.
This includes sensitive text. The shared formats are UTF-8 text and PNG up to
3 MiB per copy. Two Macs can also preserve HTML alongside plain text.
