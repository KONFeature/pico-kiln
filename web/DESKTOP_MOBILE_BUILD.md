# Desktop & Mobile Build Guide

This document explains how to build and deploy the Kiln web app as native applications for macOS and Android using Tauri.

## Table of Contents

- [macOS Application](#macos-application)
- [Android APK](#android-apk)

---

# macOS Application

## Prerequisites

- macOS (Intel or Apple Silicon)
- Rust toolchain
- Bun package manager

## Build Commands

### Standard Build (current architecture)

```bash
cd web
bun run tauri:build
```

**Output:**
- App Bundle: `src-tauri/target/release/bundle/macos/kiln.app` (~8.8 MB)
- DMG Installer: `src-tauri/target/release/bundle/dmg/kiln_0.1.0_aarch64.dmg` (~3.7 MB)

The bundle, APK and AAB sizes in this file predate the size-oriented
`[profile.release]` and the TLS-free reqwest (2026-12). Those cut the macOS
binary from 17.6 MB to 4.4 MB (`tauri build --no-bundle`), so expect smaller
artifacts; re-measure before quoting them.

### Universal Binary (Intel + Apple Silicon)

```bash
cd web
# First install both targets
rustup target add aarch64-apple-darwin x86_64-apple-darwin

# Build universal binary
bun run tauri:build:universal
```

**Output:**
- Universal App: `src-tauri/target/release/bundle/macos/kiln.app`
- Universal DMG: `src-tauri/target/release/bundle/dmg/kiln_0.1.0_universal.dmg`

## Installation

### Direct App Installation

1. Copy `kiln.app` to `/Applications/`
2. First launch: Right-click → Open (to bypass Gatekeeper for unsigned apps)

### DMG Installation

1. Open the DMG file
2. Drag `kiln.app` to Applications folder
3. First launch: Right-click → Open

## Distribution

The builds are **unsigned**. For distribution:

1. **For personal use**: Users must right-click → Open on first launch
2. **For public distribution**: Sign with Apple Developer certificate:
   ```bash
   codesign --sign "Developer ID Application: Your Name" --deep kiln.app
   ```
3. **For App Store**: Build without `--no-sign` and configure signing in `tauri.conf.json`

---

# Android APK

## Prerequisites

- Java JDK 17+ (configured with jenv)
- Android SDK with NDK installed
- Rust toolchain with Android targets
- Bun package manager

## Environment Setup

Ensure the following environment variables are set:

```bash
export ANDROID_HOME="$HOME/Library/Android/sdk"
export NDK_HOME="$ANDROID_HOME/ndk/27.1.12297006"
```

You can add these to your `~/.zshrc` or `~/.bashrc` file.

## Build Commands

### Debug Build
```bash
cd web
bun run tauri:android:build:debug
```

**Output:**
- APK: `src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk`
- Size: ~389 MB (includes debug symbols)

### Release Build
```bash
cd web
bun run tauri:android:build
```

**Output:**
- APK (unsigned): `src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release-unsigned.apk`
- AAB bundle: `src-tauri/gen/android/app/build/outputs/bundle/universalRelease/app-universal-release.aab`
- Size: ~29 MB (optimized for release)

## Signing the Release APK

The release APK is unsigned and needs to be signed before distribution.

### 1. Generate a Keystore (first time only)

```bash
keytool -genkey -v -keystore ~/kiln-release.keystore \
  -alias kiln \
  -keyalg RSA \
  -keysize 2048 \
  -validity 10000
```

### 2. Sign the APK

**IMPORTANT:** You MUST use `apksigner` (not `jarsigner`) for APKs with native libraries. `jarsigner` only supports APK v1 signatures and will cause `INSTALL_FAILED_INVALID_APK` errors.

```bash
# Find apksigner in Android SDK
APKSIGNER="$ANDROID_HOME/build-tools/36.0.0/apksigner"

# Sign with apksigner (REQUIRED for native libraries)
$APKSIGNER sign --ks ~/kiln-release.keystore \
  --out app-universal-release-signed.apk \
  src-tauri/gen/android/app/build/outputs/apk/universal/release/app-universal-release-unsigned.apk

# Or use the automated script (recommended)
./sign-and-install.sh
```

### 3. Verify the Signature

```bash
# Using apksigner from Android SDK
$ANDROID_HOME/build-tools/36.0.0/apksigner verify -v app-universal-release-signed.apk

# Should show:
# Verified using v2 scheme (APK Signature Scheme v2): true
# Verified using v3 scheme (APK Signature Scheme v3): true
```

## Installing on Android Device

### Via ADB (Android Debug Bridge)

```bash
# Install debug version
adb install src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk

# Install signed release version
adb install app-universal-release-signed.apk
```

### Via File Transfer

1. Copy the APK to your Android device
2. Enable "Install from Unknown Sources" in device settings
3. Open the APK file to install

## Google Play Store Distribution

To publish on Google Play Store:

1. Sign the AAB bundle instead of the APK
2. Upload the signed AAB to Google Play Console
3. Google Play will optimize and sign APKs for different device configurations

```bash
# Sign the AAB with apksigner
$ANDROID_HOME/build-tools/36.0.0/apksigner sign --ks ~/kiln-release.keystore \
  --out app-universal-release-signed.aab \
  src-tauri/gen/android/app/build/outputs/bundle/universalRelease/app-universal-release.aab
```

## Development Workflow

### Running in Dev Mode

```bash
cd web
bun run tauri:android
```

This starts the app in development mode on a connected Android device or emulator.

### Open in Android Studio

```bash
cd web
bun run tauri android build --open
```

This opens the project in Android Studio for advanced debugging and configuration.

## Configuration

The Android app configuration is managed in:

- `src-tauri/tauri.conf.json` - Main Tauri configuration
- `src-tauri/gen/android/app/build.gradle.kts` - Android-specific build settings
- `src-tauri/gen/android/app/src/main/res/xml/network_security_config.xml` - Network security

### Key Settings

- **App ID:** `com.nivelais.kiln`
- **Min SDK:** 24 (Android 7.0)
- **Target SDK:** 36
- **Supported ABIs:** arm64-v8a, armeabi-v7a, x86, x86_64
- **Cleartext Traffic:** Enabled (allows HTTP connections to Pico device)

### Network Security

The app allows HTTP (cleartext) traffic to connect to the Pico device on your local network. This is configured in:

- `build.gradle.kts`: `manifestPlaceholders["usesCleartextTraffic"] = "true"`
- `network_security_config.xml`: `<base-config cleartextTrafficPermitted="true">`

Without this configuration, Android would block HTTP connections and only allow HTTPS.

## Troubleshooting

### NDK Not Found

If you see "NDK not found" errors, ensure `NDK_HOME` is set correctly:

```bash
export NDK_HOME="$ANDROID_HOME/ndk/27.1.12297006"
```

### Rust Targets Missing

Install required Android targets:

```bash
rustup target add aarch64-linux-android armv7-linux-androideabi i686-linux-android x86_64-linux-android
```

### Build Fails with Gradle Errors

Clean the build cache:

```bash
cd src-tauri/gen/android
./gradlew clean
cd ../../..
```

## File Locations

- **Debug APK:** `389 MB` at `src-tauri/gen/android/app/build/outputs/apk/universal/debug/`
- **Release APK:** `29 MB` at `src-tauri/gen/android/app/build/outputs/apk/universal/release/`
- **AAB Bundle:** `14 MB` at `src-tauri/gen/android/app/build/outputs/bundle/universalRelease/`

## Additional Resources

- [Tauri Android Documentation](https://tauri.app/v1/guides/building/android)
- [Android App Signing](https://developer.android.com/studio/publish/app-signing)
- [Google Play Console](https://play.google.com/console)
