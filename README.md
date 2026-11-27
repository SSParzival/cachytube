<p align="center">
  <img src="assets/logo.png" alt="Cachytube" width="96">
</p>

<h1 align="center">Cachytube</h1>

Cliente nativo de YouTube compilado solo para este equipo: CachyOS, Intel i5-14600KF
(x86-64-v3), Radeon RX 9070 XT, KDE Plasma en Wayland. Es una versión de
[Stream Tube](https://github.com/Avaneesh-Inamdar/Stream-Tube-Desktop) (Rust + GPUI + libmpv)
con el tema Bisexual Midnight sobre negro AMOLED, sin Shorts, sin Explorar y sin
soporte para Windows ni macOS.

## Qué hace

- Reproduce el stream directamente con libmpv, así que YouTube nunca carga anuncios.
- SponsorBlock, DeArrow y Return YouTube Dislike integrados.
- Inicio y Suscripciones (locales o de tu cuenta de Google), la sección Tú (historial,
  listas, ver más tarde, favoritos, descargas), canales, búsqueda, directos,
  comentarios y capítulos.
- Historial, ver más tarde, favoritos y listas en SQLite local. Importa desde Takeout,
  NewPipe, FreeTube u OPML.
- Descargas con yt-dlp y FFmpeg.
- Miniplayer (560×315, abajo a la derecha) y picture-in-picture.

## Comportamiento

- La ventana abre siempre maximizada, con la barra de título de KWin (minimizar,
  maximizar, cerrar) y se puede redimensionar. `F` pone el vídeo en pantalla completa.
- Arranca en Suscripciones y el logo lleva a Suscripciones.
- Suscripciones (con sesión iniciada) muestra el feed de la cuenta del más nuevo al más
  antiguo, con los directos arriba. Al llegar al final carga la página siguiente, igual
  que youtube.com. La página se actualiza sola cada 10 minutos y guarda el último feed
  para mostrarlo al instante al abrir la app.
- Los vídeos abren en modo teatro (`T` lo alterna) a 1,5×.
- Sin reproducción automática: al terminar un vídeo, o un vídeo de una lista, se detiene.
  Tampoco hay vistas previas al pasar el ratón.
- Fuera: Shorts (en feeds, búsqueda, canales y suscripciones), Explorar, los chips de
  categoría ("All", "Music", "Gaming"…), el interruptor de autoplay y los vídeos
  sugeridos al ver un vídeo (la columna "Up next" ya no existe ni se descarga).

## IA de YouTube desactivada

- Siempre el audio original: los doblajes automáticos nunca se eligen solos (el ajuste
  "Force original audio" desapareció; en el menú de audio sigues pudiendo elegir otra pista).
- Sin subtítulos generados por reconocimiento de voz ni traducciones automáticas: solo
  los subtítulos subidos por el canal.
- Sin el botón "Jump ahead" (salto a la parte más vista) ni su ajuste.
- La barra de progreso mantiene el punto elegido hasta que mpv termina de saltar, y
  una pulsación cerca de la barra cuenta aunque el ratón no se haya movido antes.

## Ajustes impuestos

Tomados de la configuración de Enhancer for YouTube: volumen 65, calidad 1080p,
chat oculto, tarjetas y anotaciones ocultas, comentarios visibles y
ordenados por relevancia, 6 columnas en los feeds y 8 en la pestaña Vídeos de un canal,
fondo `#000000`, texto `#CFCFCF` y `#C2C2C2`, idioma en_US.

Dos valores de esa configuración se reemplazaron por instrucciones explícitas: la
velocidad (1,75 → 1,5) y el autoplay (allí activado, aquí eliminado). El acento morado
`#A600FF` no se usa porque `customtheme` estaba en `false`; el acento sigue siendo `#D60270`.

## Tema

Bisexual Midnight sobre negro AMOLED, con estructura de YouTube de 2014: cabecera plana con una franja
de la bandera, esquinas de 2 px, avatares cuadrados, botones rectangulares con borde
de 1 px, sin degradados en la interfaz, sin brillos y sin sombras decorativas.

| Uso | Color |
|---|---|
| Acento (barra de progreso, suscribirse, logo) | `#D60270` |
| Chip activo | `#9B4F96` |
| Franja y enlaces del tema claro | `#0038A8` |
| Fondo y barras | `#000000` |
| Menús / hover / bordes | `#0A070D` / `#2A1A31` / `#2B1F33` |
| Texto / secundario | `#CFCFCF` / `#C2C2C2` |

Los tests (`npm test`) comprueban que todo el texto cumple WCAG AA (cuerpo ≥ 7:1 sobre
el fondo) en los temas oscuro y claro.

## Rendimiento y memoria

- Compilado con `-C target-cpu=native` (Raptor Lake), LTO completo, `codegen-units = 1`
  y enlazado con mold (`.cargo/config.toml`).
- Decodificación por hardware con Vulkan Video (RADV), con VA-API como respaldo. Vulkan
  no carga el driver VA-API de Mesa ni su LLVM y copia los cuadros a la RAM con menos CPU.
- Conversión de color con libswscale en vez de zimg. A 2x en 1080p60 gasta la mitad de CPU
  (≈3 ms por cuadro en un solo hilo, contra 0,6 ms repartidos en todos los núcleos).
- mpv dibuja cada cuadro en formato `bgra` directamente en el búfer que recibe la
  interfaz, sin un segundo búfer de 8 MB ni una pasada extra para fijar el alfa.
- Un cuadro de vídeo vuelve a dibujar solo el reproductor. La barra superior, la barra
  lateral y la página quedan en caché (vista raíz `Shell`).
- La ventana sigue dibujando a la frecuencia del monitor cuando no tiene el foco (GPUI
  la limitaba a ~30 fps), así que un vídeo en un monitor no se ralentiza al trabajar en el otro.
- Búfer de mpv: 32 MiB hacia delante (30 s) y 8 MiB hacia atrás. El proxy pide el
  siguiente trozo de 8 MiB mientras entrega el actual.
- El progreso del historial se guarda en un hilo aparte y SQLite usa `synchronous=NORMAL`.
- Mientras se reproduce un vídeo, KDE no apaga ni bloquea la pantalla ni suspende el
  equipo (`org.freedesktop.ScreenSaver` y `PowerManagement.Inhibit`). Si es solo audio,
  únicamente no suspende. Los controles multimedia de Plasma y de los audífonos llegan
  por MPRIS, que también acepta cambiar la velocidad.
- Sin vista previa al pasar el ratón (abría un segundo mpv). Modo ambiente y búsqueda
  de actualizaciones desactivados.
- Fuentes: el sistema de texto de GPUI indexa todas las fuentes instaladas al arrancar
  (1352 archivos en este equipo). El lanzador apunta `FONTCONFIG_FILE` a una lista corta
  (Inter, Noto para otros alfabetos y emoji, DejaVu para subtítulos; 74 archivos) que
  `npm run install-app` genera en `~/.local/share/Cachytube/`.
- Solo Vulkan: `vendor/gpui-pre-wgpu` desactiva el backend GL de wgpu, que cargaba
  libgallium y libEGL de Mesa sin usarlos.
- Miniaturas de vídeo decodificadas a 480×270 como máximo (las tarjetas miden unos
  370 px de ancho a 2560 px con 6 columnas) y caché de imágenes de 64 MB.
- Redimensionar: la lista de suscripciones y los grupos de canales se leen de memoria
  (antes, 2 o 3 consultas SQLite por fotograma: 33,7 µs cada una frente a 0,05 µs, y
  esperando al mismo cerrojo que las descargas del feed). La posición de la ventana ya no
  se guarda mientras se arrastra.
- Sin el reinicio automático en X11 de upstream: era un hilo que, si la ventana no se
  dibujaba en 12 s, relanzaba la app en X11 y lo dejaba guardado.
- El lanzador fija `MALLOC_ARENA_MAX=2`.

Medido con el binario release en una sesión KWin sin pantalla a 2560×1440, con el perfil
real (sesión iniciada, 121 suscripciones):

| | Antes | Ahora |
|---|---|---|
| Arranque en frío (fuentes fuera de la caché de disco) | 2632 ms | 284 ms |
| Arranque en caliente | 138 ms | 58 ms |
| RSS en Suscripciones, 12 s | 224 MB | 171 MB |
| RSS reproduciendo 1080p60 en modo teatro, 30 s | | 387 MB |

Reproduciendo el mismo vídeo 1080p60 a 2x (120 cuadros por segundo) en KWin sin
pantalla a 60 Hz, con perfil limpio, de la 0.7.1 a la 0.8.0:

| | 0.7.1 | 0.8.0 |
|---|---|---|
| CPU del proceso | 124–128 % | 50–52 % |
| RSS | 349–370 MB | 313–330 MB |
| Cuadros mostrados con otra ventana enfocada | ~28/s | 60/s (la frecuencia de la pantalla) |
| La app entera redibujada por cuadro | sí (60/s) | no (0/s) |

## Instalar desde un release

Cada [release](https://github.com/SSParzival/cachytube/releases) trae
`cachytube-<versión>-linux-x86_64-v3.tar.gz`, compilado para x86-64-v3 (AVX2, Intel
Haswell / AMD Zen o más nuevos):

```sh
sudo pacman -S --needed mpv
tar xf cachytube-*-linux-x86_64-v3.tar.gz && cd cachytube-*/
sh packaging/linux/install.sh
```

Ajustes → Updates busca los releases de este fork (o al arrancar, con
"Check for updates at startup" activado).

## Compilar e instalar

```sh
sudo pacman -S --needed rust clang mold mpv nodejs npm
sudo pacman -S --needed yt-dlp ffmpeg   # opcional: descargas por encima de 360p
npm run build          # cargo build --release
npm run install-app    # binario en ~/.local/bin, menú y acceso directo en el escritorio
npm test               # cargo test
```

`npm run install-app` deja `Cachytube.desktop` en la carpeta del escritorio
(`xdg-user-dir DESKTOP`) y copia el icono al tema activo (`Sweet-Purple-Filled`) con el
mismo formato que los demás lanzadores: placa AMOLED, borde con el degradado de la
bandera y el glifo en el mismo degradado. Para quitarlo: `sh packaging/linux/install.sh --uninstall`.

## Datos

`~/.local/share/Cachytube/` (base de datos `streamtube.db` y `settings.json`).
`STREAMTUBE_DATA_DIR=/otra/ruta` arranca con un perfil aparte.

## Estructura

```
src/
  api/       cliente Innertube, extracción de streams, inicio de sesión, SponsorBlock/DeArrow/RYD
  player/    binding de libmpv, controlador, interfaz del reproductor, proxy local
  ui/        ventana, páginas, tarjetas, PiP; paleta y tests del tema en ui/mod.rs
  feed.rs    feed local de suscripciones
  import.rs  importación Takeout / NewPipe / FreeTube / OPML
  store.rs   SQLite y ajustes
```

## Problemas conocidos

YouTube a veces responde "Sign in to confirm you're not a bot". Iniciar sesión en la
app o actualizar yt-dlp suele resolverlo.

## Créditos y licencia

Basado en Stream Tube de Avaneesh Inamdar. Usa [mpv](https://mpv.io),
[yt-dlp](https://github.com/yt-dlp/yt-dlp), [SponsorBlock](https://sponsor.ajay.app),
[DeArrow](https://dearrow.ajay.app), [Return YouTube Dislike](https://returnyoutubedislike.com),
[GPUI](https://www.gpui.rs), [FFmpeg](https://ffmpeg.org) y el archivo de anotaciones de
[Archive Team](https://wiki.archiveteam.org/index.php/YouTube/Annotations).
No tiene relación con YouTube ni Google.

[MIT](LICENSE)
