# Building Heimdall

This guide covers building Heimdall from source on various platforms.

## Prerequisites

- **Rust** (1.70+): https://rustup.rs/
- **Node.js** (20+): https://nodejs.org/

> **Note**: Heimdall has no GIS library to install: raster, vector and CRS support come from [terrio](https://github.com/opengeos/terrio), a pure-Rust crate built with the app. The dependencies below are what Tauri itself needs.

## Platform-Specific Dependencies

### macOS

Xcode Command Line Tools (`xcode-select --install`). Nothing else.

### Ubuntu/Debian

```bash
sudo apt-get update
sudo apt-get install -y \
    libgtk-3-dev \
    libwebkit2gtk-4.1-dev \
    libayatana-appindicator3-dev \
    librsvg2-dev \
    patchelf \
    xdg-utils
```

### Arch Linux

```bash
sudo pacman -S gtk3 webkit2gtk-4.1 libayatana-appindicator librsvg patchelf xdg-utils
```

> **Note**: Building AppImage on Arch Linux requires Docker due to `linuxdeploy` compatibility issues. Use `make docker-build-linux` instead.

### Windows

Visual Studio Build Tools with the "Desktop development with C++" workload, and the WebView2 runtime (preinstalled on Windows 11).

## Building

### Development Mode

```bash
# Clone the repository
git clone https://github.com/tapiab/heimdall.git
cd heimdall

# Install dependencies
npm install

# Run in development mode
make dev
```

### Production Build

```bash
# Build for production
make tauri-build
```

### Docker Build (Linux AppImage)

Build Linux AppImage from macOS, Windows, or non-Ubuntu Linux distros:

```bash
# Build x86_64 AppImage
make docker-build-linux

# Build ARM64 AppImage
make docker-build-linux-arm64
```

### Cross-Platform Builds (macOS)

```bash
# Build for Apple Silicon
npm run tauri:build -- --target aarch64-apple-darwin

# Build for Intel
npm run tauri:build -- --target x86_64-apple-darwin
```

## Build Outputs

Production builds are located in `src-tauri/target/release/bundle/`:

| Platform | Artifacts                   |
| -------- | --------------------------- |
| macOS    | `.dmg`, `.app`              |
| Windows  | `.msi`, `.exe`              |
| Linux    | `.deb`, `.rpm`, `.AppImage` |

## CI/CD

The project includes GitHub Actions (`.github/workflows/ci.yml`) for automated multi-platform builds.

### Pipeline Stages

1. **Lint**: JavaScript and Rust linting
2. **Test**: Unit tests (Vitest + cargo test)
3. **Build**: Multi-platform builds

### Supported Build Targets

| Platform | Architecture          | Artifacts                   |
| -------- | --------------------- | --------------------------- |
| Linux    | x86_64                | `.deb`, `.rpm`, `.AppImage` |
| Linux    | ARM64                 | `.deb`, `.AppImage`         |
| macOS    | x86_64                | `.dmg`                      |
| macOS    | ARM64 (Apple Silicon) | `.dmg`                      |
| Windows  | x86_64                | `.msi`, `.exe`              |

## Troubleshooting

### HTTPS reads fail on an older x86-64 CPU

terrio's default TLS backend needs AVX2/ADX/BMI2. Heimdall enables terrio's `ring-fallback` feature, which needs a C compiler at build time (clang or MSVC) and covers older CPUs.

### Corporate proxy or private certificate authority

terrio does not read the system keychain. Point it at a PEM bundle with `TERRIO_HTTP_CAINFO=/path/to/ca.pem`.

### WebKit errors on Linux

If you see `EGL_BAD_PARAMETER` errors, the application sets `WEBKIT_DISABLE_DMABUF_RENDERER=1` automatically on startup.

### Windows build issues

Ensure the MSVC C++ build tools are installed: terrio's TLS fallback compiles C code.
