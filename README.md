# AgentDesk Linux (`x86_64`)

Cliente gráfico nativo en Rust (`gpui-kit` + Vulkan/Wayland/X11) para **AgentDesk** en Linux, manteniendo paridad funcional 1:1 con el cliente Windows de [`jdolan-exalink/agentdesk`](https://github.com/jdolan-exalink/agentdesk) (`v0.2.7`).

---

## Arquitectura del Workspace

- `apps/desktop-gpui` (binario **`agentdesk`**): UI GPUI completa (libreta en árbol, sesiones en ventanas/pestañas, terminal SSH integrada, explorador/transferencia de archivos, RMM, alertas preventivas, reportes, automatización y Copiloto IA), bandeja del sistema (`ksni` StatusNotifierItem sobre D-Bus puro), instancia única (`$XDG_RUNTIME_DIR`) y servicio desatendido `systemd` (`--service` / `--install`).
- `crates/protocol`: esquema binario/JSON compartido con el servidor central.
- `crates/identity`: identidad Ed25519, túnel E2EE `Noise_XX` y sellado local de secretos (`ChaCha20-Poly1305` vinculado a `/etc/machine-id` + UID).
- `crates/capture`: captura de pantalla, H.264, audio, portapapeles, pizarra, puntero remoto, impresión CUPS y diagnóstico de sesión.
- `crates/transport`: túnel relay/P2P, motor de archivos (`FsEngine`) con puntos de montaje Linux (`/proc/mounts` + `statvfs` + `user-dirs.dirs`) y Wake-on-LAN (`/sys/class/net` + `getifaddrs`).
- `crates/rmm`: métricas/salud en vivo (`/proc/*`, `journalctl`, `pstore`), inventario de hardware, recursos GPU/discos/sesiones (`loginctl`), reinicio y bloqueo remoto.

---

## Dependencias del sistema por distribución (`x86_64`)

### CachyOS / Omarchy / Arch Linux
```bash
sudo pacman -S --needed rustup cmake clang pkgconf git \
  wayland libxkbcommon libx11 libxcb libxrandr libxfixes libxtst libxdamage \
  pipewire libpulse ffmpeg vulkan-icd-loader fontconfig cups
# En máquinas virtuales sin GPU Vulkan dedicada:
sudo pacman -S --needed vulkan-swrast
```

### Debian / Ubuntu / Linux Mint
```bash
sudo apt update && sudo apt install -y \
  build-essential cmake clang pkg-config git curl \
  libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libx11-dev libxcb1-dev libxrandr-dev libxfixes-dev libxtst-dev libxdamage-dev \
  libpipewire-0.3-dev libpulse-dev libavcodec-dev libavutil-dev \
  libvulkan-dev mesa-vulkan-drivers libfontconfig1-dev libcups2-dev
```

### Fedora
```bash
sudo dnf install -y \
  gcc gcc-c++ clang cmake pkgconf-pkg-config git \
  wayland-devel libxkbcommon-devel libxkbcommon-x11-devel \
  libX11-devel libxcb-devel libXrandr-devel libXfixes-devel libXtst-devel libXdamage-devel \
  pipewire-devel pulseaudio-libs-devel ffmpeg-free-devel \
  vulkan-loader-devel mesa-vulkan-drivers fontconfig-devel cups-devel
```

---

## Compilación rápida

```bash
cargo build --release -p agentdesk-linux
./target/release/agentdesk
```

---

## Hoja de ruta

- **Fase 0 (actual):** Workspace Linux limpio, rutas XDG, instancia única, bandeja `ksni`, servicio `systemd` + Polkit (`--install` / `--service`), sellado local `ChaCha20-Poly1305`, RMM/FS/WOL/CUPS y selección automática de shell `bash`.
- **Fase 1 (Visor remoto):** Decodificación H.264 (`libavcodec` VA-API/NVENC/SW compatible con High Profile de Windows), audio + voz (`libpulse`), portapapeles texto/archivos y atención de ventana.
- **Fase 2 (Host remoto Linux):** Captura e inyección nativa en **X11** (`MIT-SHM + XDamage + XRandR + XFixes + XTest`) y **Wayland** (`ashpd` RemoteDesktop/ScreenCast + PipeWire + `restore_token` + `/dev/uinput`), codificación H.264 baja latencia, captura de audio del sistema (`@DEFAULT_MONITOR@`), pizarra y puntero remoto.
- **Fase 3 (RMM & Seguridad):** Integración opcional con Freedesktop Secret Service (`oo7`), pruebas unitarias y end-to-end contra servidor real.
- **Fase 4 (Acceso desatendido & Auto-update):** `--session-helper` para sesiones gráficas vía `logind` y auto-actualización firmada Ed25519 para Linux.
- **Fase 5 (Empaquetado):** `.deb`, `.rpm`, `PKGBUILD` (Arch/CachyOS/Omarchy) y `.tar.gz` / AppImage.
