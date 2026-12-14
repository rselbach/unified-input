# unified-input

Share a keyboard, mouse and clipboard between two computers running macOS
or Linux on Wayland. Move either pointer through the shared edge to control
the other computer with that mouse and keyboard. Cross back to return.
Release held keys and mouse buttons before switching.

## Pair once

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

## Adjust the display position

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

Run `unified-input position` to see what’s saved locally. Set the position
on only one computer and keep some overlap, or pointer sharing pauses.
Run `unified-input position reset` on the computer you adjusted to restore
the original pairing without entering another code.

## Start sharing

Run `unified-input` on both computers. They find each other automatically
through `_unified-input._tcp.local.` and reconnect after a disconnect.
Stop with Ctrl-C.

- **macOS** — Grant Accessibility access when prompted and restart the command.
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
