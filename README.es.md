<p align="center">
  <img src="icon/takeout-meta.png" width="128" alt="Icono de takeout-meta">
</p>

<h1 align="center">takeout-meta</h1>

<p align="center">
  Devuelve a tus fotos las fechas, los lugares y las personas de Google Takeout. Un solo <code>.exe</code>, sin instalación.
</p>

<p align="center">
  <a href="README.md">English</a> • <b>Español</b>
</p>

<p align="center">
  <img src="docs/screenshots/main-es.png" width="620" alt="takeout-meta después de revisar una carpeta con 304 archivos">
</p>

Cuando exportas Google Fotos con Takeout, la fecha, el lugar, la descripción y las personas de cada
foto suelen quedar en un archivo `.json` aparte. Si copias esas fotos a otra galería, muchas
aparecen en un día equivocado o sin lugar.

takeout-meta lee esos `.json` y vuelve a poner los datos dentro de tus fotos y videos. También
corrige las fechas de archivo que muestra Windows.

> [!NOTE]
> takeout-meta está hecho para **Windows 10 u 11 de 64 bits**. No tiene relación con Google.

---

## Qué hace

- escribe la **fecha de captura**, el **lugar (GPS)**, la **descripción** y las **personas etiquetadas** en cada archivo
- corrige las fechas de *creación* y *modificación* en Windows
- **te enseña qué cambiaría** antes de tocar nada
- solo escribe lo que falta o es distinto: si lo pasas otra vez por la misma carpeta, no escribe nada
- comprueba que la **imagen queda idéntica** antes de sustituir una foto
- encuentra el `.json` correcto aunque Google haya recortado o numerado su nombre
- reconoce los clips de las fotos en movimiento, con o sin extensión
- puede quitar los `.json` que ya no hacen falta, a la Papelera o para siempre
- muestra la velocidad de lectura y escritura, y guarda una lista de problemas para Excel
- interfaz en español e inglés

---

## Cómo empezar

### 1. Descárgalo

**[Descarga el último takeout-meta.exe](https://github.com/haiscs/takeout-meta/releases/latest)**

Sin instalador, sin permisos de administrador y sin Visual C++ Redistributable.

### 2. Descomprime tu Takeout

Extrae todos los `.zip` del Takeout en la misma carpeta, para que cada foto quede junto a su `.json`.

### 3. Ábrelo

Haz doble clic en `takeout-meta.exe` y elige la carpeta del Takeout, o arrastra la carpeta sobre el
`.exe`.

El `.exe` no está firmado, así que Windows SmartScreen puede avisarte la primera vez. Pulsa
**Más información** y después **Ejecutar de todas formas**.

### 4. Revisa

Pulsa **Revisar**. Lee todo y no cambia nada. Verás una lista de lo que se haría.

<p align="center">
  <img src="docs/screenshots/result-es.png" width="620" alt="Resultado de la revisión: cuántas fotos y videos recibirían cada dato">
</p>

### 5. Aplica

Si los números te parecen bien, pulsa **Aplicar cambios**.

> [!IMPORTANT]
> Guarda una copia de seguridad de tu Takeout, al menos hasta que compruebes el resultado.

---

## Qué se escribe en cada formato

| Formato | Fecha | Lugar | Descripción | Personas |
|---|---|---|---|---|
| JPG, PNG, WebP | sí | sí | sí | sí |
| HEIC, HEIF | sí | sí | sí | no |
| GIF | sí | sí | sí | sí |
| MP4, MOV, M4V, 3GP | sí | sí | no | no |
| Otros (BMP, TIFF, RAW, AVI, MKV…) | solo la fecha de Windows | no | no | no |

Cuando algo no se puede guardar dentro de un archivo, su `.json` se conserva.

Los GIF no tienen EXIF, así que sus datos se guardan como XMP. El Explorador de Windows y la mayoría
de galerías de móvil no leen el XMP de los GIF, pero sí ven la fecha de Windows correcta.

---

## Quitar los .json

Viene desactivado. Si lo activas, un `.json` solo se quita cuando **todo** lo que guarda ya está
dentro de su foto o video.

- **Enviar a la Papelera** (por defecto): los puedes recuperar. Si la unidad no tiene Papelera, o
  está desactivada, no se borra nada y la app te avisa.
- **Borrar para siempre**: no hay vuelta atrás.

---

## Cómo decide

- **La hora es distinta:** se corrige, aunque sea por un segundo.
- **La hora difiere en horas exactas:** casi siempre es la zona horaria, así que la foto conserva su
  hora. Si el nombre del archivo lleva una fecha que coincide con la de Google, gana la de Google.
- **No hay `.json`:** usa la fecha que la foto lleva dentro y, si no tiene, la del nombre. Si tampoco
  hay, el archivo no se toca y aparece en una lista.
- **Es el clip de una foto en movimiento:** su contenido no se toca. Solo recibe la fecha de Windows
  de su foto.

---

## ¿Es privado?

Sí. takeout-meta trabaja solo en tu equipo y nunca se conecta a internet. El único ajuste que guarda
es el idioma, en `%APPDATA%\takeout-meta`.

---

## Documentación

Los documentos técnicos están en inglés:

- **[Arquitectura](docs/ARCHITECTURE.md)**: cómo está hecho y por qué.
- **[Pruebas](docs/TESTING.md)**: qué cubren las pruebas automáticas y cómo ejecutarlas.
- **[Registro de cambios](CHANGELOG.md)**: qué cambió en cada versión.

---

## Compilar desde el código

Necesitas Windows 10/11 x64, [Rust](https://rustup.rs) (estable, 1.101 o posterior) y
**Visual Studio Build Tools 2022** con la carga de trabajo *Desarrollo para el escritorio con C++*.

```powershell
git clone https://github.com/haiscs/takeout-meta.git
cd takeout-meta
cargo build --release
```

El `.exe` queda en `target\release\takeout-meta.exe`. Para ejecutar las pruebas:

```powershell
cargo test --release
```

---

## Licencia

takeout-meta se publica con la [licencia MIT](LICENSE). Las bibliotecas incluidas en el `.exe` y sus
licencias están en [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).

Hecho por [@haiscs](https://github.com/haiscs), con ayuda de Claude (el asistente de IA de
Anthropic) en el código, las pruebas y la documentación.
