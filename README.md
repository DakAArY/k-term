# k-term

Emulador de terminal para Linux acelerado por GPU, escrito en Rust sobre `wgpu`. Cada comando es un bloque con su salida, su estado y su duración, y un panel lateral muestra el sistema en tiempo real junto a tus gifs.

> **Pre-alpha:** en desarrollo activo. La configuración y la arquitectura pueden cambiar.

![Estilo terminal vieja](docs/retro.png)

## Características

- **Bloques por comando:** copia el comando o su salida, repítelo, pliégalo o filtra dentro de él. El borde cambia de color si falló.
- **Panel del sistema:** logo de la distro, información elegible y métricas en vivo (CPU, temperatura, memoria, disco, red), más gifs, videos o imágenes en bucle. Va a la derecha, izquierda, arriba o abajo.
- **Cinco estilos globales** con sus propios temas, formas de bloque y animaciones.
- **Pestañas, búsqueda, historial y hints** para abrir o copiar URLs, rutas y hashes sin ratón.
- **Modo desplegable** (tipo Quake) con `k-term --toggle`.
- **Imágenes** con el protocolo gráfico de kitty, enlaces OSC 8, portapapeles OSC 52 y salida sincronizada.
- **Contraste mínimo** configurable, para que el texto tenue siga siendo legible.
- Todo se ajusta desde un menú dentro de la terminal, y el archivo de configuración se recarga al guardarlo.

## Estilos

Se cambian en `Ctrl+Shift+P` → `Estilo`. Cada pieza (tema, forma de bloque, animación, vista del panel) se puede cambiar después por separado.

| Estilo | Bloques | Animación | Temas |
|---|---|---|---|
| terminal vieja | retro, con CRT | barrido | Ámbar, Fósforo, Terminal azul |
| moderno | redondeados con sombra | deslizar | Catppuccin, Nord, Tokyo Night |
| cyberpunk | borde neón | pulso | Neón rojo, Synthwave, Ácido |
| ctOS | corchetes en las esquinas | destello | ctOS, DedSec |
| minimalista | línea lateral | ninguna | Grafito, Papel, Gruvbox |

| | |
|---|---|
| ![Moderno](docs/modern.png) | ![Cyberpunk](docs/cyberpunk.png) |
| ![ctOS, con el panel arriba](docs/ctos.png) | ![Minimalista, tema Papel](docs/minimal.png) |

## Instalación

Necesitas Rust 1.88 o posterior y una GPU con Vulkan u OpenGL.

```sh
git clone https://github.com/DakAArY/k-term.git
cd k-term
cargo build --release
install -Dm755 target/release/k-term ~/.local/bin/k-term
```

Programas opcionales, que se usan si están instalados:

| Programa | Para qué |
|---|---|
| `ffmpeg` | gifs, videos e imágenes del panel |
| `lspci` | nombre de la GPU en el panel |
| `notify-send` | aviso al terminar comandos de más de 10 s si no estás mirando |
| `xdg-open` | abrir enlaces y rutas |

Los bloques necesitan integración con el shell. Se activa sola en **zsh**, **bash** y **fish**, sin tocar tus dotfiles.

Para que aparezca en el menú de aplicaciones, crea `~/.local/share/applications/k-term.desktop`. `Exec` necesita la ruta completa si `~/.local/bin` no está en el `PATH` de tu sesión:

```ini
[Desktop Entry]
Type=Application
Name=k-term
Exec=k-term
Icon=utilities-terminal
Terminal=false
Categories=System;TerminalEmulator;
StartupWMClass=k-term
```

## Atajos

Todos se pueden cambiar en `Ctrl+Shift+P` → `Controles`.

| Atajo | Acción |
|---|---|
| `Ctrl+Shift+P` | Ajustes |
| `Ctrl+Shift+I` | Mostrar u ocultar el panel |
| `Ctrl+Shift+T` / `Ctrl+Shift+W` | Nueva pestaña / cerrar |
| `Ctrl+Tab` / `Ctrl+Shift+Tab` | Pestaña siguiente / anterior |
| `Alt+1` … `Alt+9` | Ir a una pestaña |
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copiar / pegar |
| `Ctrl+Shift+F` / `Ctrl+Shift+G` | Buscar / filtrar dentro del bloque |
| `Ctrl+Shift+H` | Historial de comandos |
| `Ctrl+Shift+E` | Hints: abrir (o copiar con `Shift`) lo que hay en pantalla |
| `Ctrl+Shift+↑` / `Ctrl+Shift+↓` | Seleccionar el bloque anterior / siguiente |
| `Ctrl+Shift+Z` | Plegar bloque |
| `Ctrl+Shift+X` / `Ctrl+Shift+R` | Copiar el comando / repetirlo |
| `Ctrl+Shift+Espacio` | Modo navegación |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Zoom |

El clic derecho abre un menú con las acciones del bloque.

## Panel

![Menú de ajustes, con el panel abajo](docs/menu.png)

En `Ctrl+Shift+P` → `Panel` eliges posición, vista (gráfica, barras, segmentos o texto), qué datos mostrar y qué gifs o videos reproducir. Los medios se reproducen sin audio, a 25 fps y 480 px como máximo.

El panel se oculta solo cuando ocuparía más de la mitad de la ventana.

## Configuración

El archivo es `~/.config/kterm/kterm.toml` y se crea en el primer arranque. Ejemplo parcial; lo que falte toma su valor por defecto:

```toml
[font]
family = "FiraCode Nerd Font"
size = 16.0

[ui]
style = "ctos"            # retro, modern, cyberpunk, ctos, minimal
block_style = "hud"       # retro, round, neon, hud, line
block_anim = "flash"      # none, scan, slide, pulse, flash
opacity = 0.85
crt = 0.0                 # intensidad de las líneas de barrido, de 0 a 1
min_contrast = 3.0        # 1 lo desactiva
quake = false             # ventana desplegable

[panel]
show = true
side = "right"            # right, left, top, bottom
style = "graph"           # graph, bars, segments, text
fields = ["kernel", "uptime", "cpu_use", "temp", "memory", "net_down", "net_up"]
media = ["~/Imágenes/algo.gif"]
```

`fields` se dibuja en el orden en que lo escribas. Valores posibles: `host`, `kernel`, `uptime`, `packages`, `shell`, `wm`, `cpu`, `gpu`, `cpu_use`, `temp`, `memory`, `disk`, `lan`, `net_down` y `net_up`.

En el archivo, `ui.style` solo decide qué temas ofrece el menú. Para aplicar un estilo completo, elígelo desde Ajustes.

### Terminal desplegable

Activa `Desplegable` en Ajustes y asigna `k-term --toggle` a una tecla de tu compositor o entorno de escritorio. En niri, por ejemplo:

```kdl
binds {
    F12 { spawn "k-term" "--toggle"; }
}
```

En Wayland la posición de la ventana la decide el compositor: usa una regla para el `app-id` `k-term`.

## Desarrollo

```sh
cargo test
cargo run
```

| Ruta | Contenido |
|---|---|
| `src/app.rs` | ventana, eventos, pestañas y menús |
| `src/panel.rs` | datos del sistema y reproducción de medios |
| `src/config/` | configuración, estilos, temas y atajos |
| `src/pty/` | shell y su integración |
| `src/terminal/` | emulación, scrollback y gráficos de kitty |
| `src/render/` | motor `wgpu` y shaders WGSL |

La fuente incluida, [FiraCode Nerd Font](https://github.com/ryanoasis/nerd-fonts), se distribuye bajo la SIL Open Font License 1.1.
