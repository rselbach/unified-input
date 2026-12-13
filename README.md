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
