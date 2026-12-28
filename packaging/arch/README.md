# RustyFiles on Omarchy (Arch Linux + Hyprland + Wayland)

## Build & Install via `makepkg`

```bash
cd packaging/arch
makepkg -si
```

Wait for `cargo build --frozen --release` to compile `rustyfiles` and `directlook`, then accept `pacman` prompts to install binaries (`/usr/bin/rustyfiles`, `/usr/bin/directlook`), `/usr/share/applications/rustyfiles.desktop`, icons under `/usr/share/icons/hicolor/`, and the MIT license.

## Hyprland Window Rules (DirectLook Floating Preview)

Add the following rules to `~/.config/hypr/hyprland.conf` (or your Omarchy `windowrules.conf`) so Spacebar previews float and center cleanly without tiling over panes:

```ini
windowrulev2 = float, class:^(directlook)$
windowrulev2 = center, class:^(directlook)$
windowrulev2 = stayfocused, class:^(rustyfiles)$, initialTitle:^$
```

Quick Search uses in-app `Ctrl+K` and `Alt+Space` so it does not collide with Omarchy's `Super+Space` launcher.

## Optional: Set as Default File Manager & Keybind

Set RustyFiles as the default handler for folders (`inode/directory`):

```bash
xdg-mime default rustyfiles.desktop inode/directory
```

Add an Omarchy/Hyprland shortcut in `~/.config/hypr/bindings.conf`:

```ini
bindd = SUPER SHIFT, F, File manager, exec, rustyfiles
```
