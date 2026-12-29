"""Builds target/android/nadavoria.apk without Gradle: python scripts/android.py [--release] [--install]
A release is signed with the key of NADAVORIA_KEYSTORE and NADAVORIA_KEYSTORE_PASS."""
import argparse, os, re, shutil, subprocess, sys, zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / 'target' / 'android'
ABIS = {'arm64-v8a': 'aarch64-linux-android', 'x86_64': 'x86_64-linux-android'}
MIN_SDK, TARGET_SDK = '26', '35'
EXE = '.exe' if os.name == 'nt' else ''

def run(*args, **kw):
    subprocess.run([str(a) for a in args], check=True, **kw)

def numbers(path):
    return [int(n) for n in re.findall(r'\d+', path.name)]

def newest(folder, pattern, what):
    found = sorted(folder.glob(pattern), key=numbers)
    return found[-1] if found else sys.exit(f'No {what} in {folder}')

def version():
    text = (ROOT / 'Cargo.toml').read_text(encoding='utf-8')
    name = re.search(r'(?ms)^\[package\].*?^version = "([^"]+)"', text).group(1)
    major, minor, patch = (int(n) for n in re.match(r'(\d+)\.(\d+)\.(\d+)', name).groups())
    return name, major * 10000 + minor * 100 + patch

def sdk():
    home = Path.home()
    places = [os.environ.get('ANDROID_HOME'), os.environ.get('ANDROID_SDK_ROOT'),
              os.environ.get('LOCALAPPDATA', '') + '/Android/Sdk', home / 'Android/Sdk', home / 'Library/Android/sdk']
    for p in places:
        if p and (Path(p) / 'build-tools').is_dir():
            return Path(p)
    sys.exit('No Android SDK: set ANDROID_HOME')

def jdk():
    """One of version 17 or later: the java on PATH may be older, and d8 needs a newer one."""
    places = [os.environ.get('JAVA_HOME'), 'C:/Program Files/Android/Android Studio/jbr', '/opt/android-studio/jbr',
              '/Applications/Android Studio.app/Contents/jbr/Contents/Home']
    for p in places:
        release = Path(p or '.') / 'release'
        if p and release.is_file():
            found = re.search(r'JAVA_VERSION="(\d+)', release.read_text(errors='replace'))
            if found and int(found.group(1)) >= 17:
                return Path(p)
    sys.exit('No JDK 17 or later: set JAVA_HOME')

def library(home, abi, release, features=()):
    """Builds libnadavoria.so and returns it without its debug symbols."""
    ndk = Path(os.environ.get('ANDROID_NDK_ROOT') or newest(home / 'ndk', '27.*', 'NDK 27'))
    tools = newest(ndk / 'toolchains/llvm/prebuilt', '*', 'NDK toolchain') / 'bin'
    target = ABIS[abi]
    key = target.replace('-', '_')
    clang = tools / f'{target}{MIN_SDK}-clang{".cmd" if EXE else ""}'
    env = dict(os.environ, ANDROID_HOME=str(home), ANDROID_NDK_ROOT=str(ndk), ANDROID_NDK_HOME=str(ndk),
               # Slint's build script compiles Java, and would take an older one on PATH.
               # No CMake toolchain file: opusic-sys finds it and the ABI by ANDROID_NDK_HOME; set here it built armv7.
               JAVA_HOME=str(jdk()), CMAKE_GENERATOR='Ninja')
    env.update({f'CARGO_TARGET_{key.upper()}_LINKER': str(clang), f'CC_{key}': str(clang),
                f'CXX_{key}': str(clang).replace('-clang', '-clang++'), f'AR_{key}': str(tools / f'llvm-ar{EXE}')})
    # The SDK's cmake and ninja, for a computer that has none of its own.
    env['PATH'] += ''.join(os.pathsep + str(p / 'bin') for p in (home / 'cmake').glob('*'))
    if release:
        # Keeps the user's name out of the program, as release.ps1 does.
        env[f'CARGO_TARGET_{key.upper()}_RUSTFLAGS'] = (
            f'--remap-path-prefix={Path.home()}=~ --remap-path-prefix={ROOT}=nadavoria')
    run('cargo', 'build', '-p', 'nadavoria-android', '--target', target,
        *(['--release', '--locked'] if release else []), *features, cwd=ROOT, env=env)
    built = Path(os.environ.get('CARGO_TARGET_DIR') or ROOT / 'target') / target
    stripped = OUT / 'libnadavoria.so'
    run(tools / f'llvm-strip{EXE}', '--strip-unneeded' if release else '--strip-debug', '-o', stripped,
        built / ('release' if release else 'debug') / 'libnadavoria.so')
    return stripped

def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('--abi', choices=ABIS, help='default: arm64-v8a for a release, else x86_64 (the emulator)')
    ap.add_argument('--release', action='store_true')
    ap.add_argument('--install', action='store_true', help='onto the device that adb sees')
    ap.add_argument('--room', action='store_true', help='as fast as a release, a second app that measures rooms')
    ap.add_argument('--java-only', action='store_true', help='Java and resources alone; the APK will not start')
    a = ap.parse_args()
    abi = a.abi or ('arm64-v8a' if a.release or a.room else 'x86_64')
    keystore = os.environ.get('NADAVORIA_KEYSTORE')
    if a.release and not (keystore and os.environ.get('NADAVORIA_KEYSTORE_PASS')):
        sys.exit('A release needs NADAVORIA_KEYSTORE and NADAVORIA_KEYSTORE_PASS')

    home, java_home = sdk(), jdk()
    build_tools = newest(home / 'build-tools', os.environ.get('ANDROID_BUILD_TOOLS_VERSION', '*'), 'build tools')
    android_jar = home / 'platforms' / f'android-{TARGET_SDK}' / 'android.jar'
    if not android_jar.is_file():
        sys.exit(f'Install the SDK platform {TARGET_SDK}')
    java = java_home / 'bin' / f'java{EXE}'
    name, code = version()

    work = OUT / 'work'
    shutil.rmtree(work, ignore_errors=True)
    for part in ('gen', 'classes', 'dex'):
        (work / part).mkdir(parents=True)
    so = None if a.java_only else library(home, abi, a.release or a.room, ['--features', 'room-test'] if a.room else [])

    aapt2 = build_tools / f'aapt2{EXE}'
    run(aapt2, 'compile', '--dir', ROOT / 'android/res', '-o', work / 'res.zip')
    manifest = ROOT / 'android/AndroidManifest.xml'
    rename = []
    if a.room:
        # Beside the real app, whose songs and account it cannot touch.
        text = manifest.read_text('utf-8').replace('android:label="Nadavoria"', 'android:label="Nadavoria Room"')
        manifest = work / 'AndroidManifest.xml'
        manifest.write_text(text, 'utf-8')
        rename = ['--rename-manifest-package', 'io.github.stakova.nadavoria.room']
    run(aapt2, 'link', '-o', work / 'base.apk', '-I', android_jar, '--manifest', manifest, *rename,
        '--min-sdk-version', MIN_SDK, '--target-sdk-version', TARGET_SDK, '--version-name', name,
        '--version-code', code, '--java', work / 'gen', *([] if a.release else ['--debug-mode']), work / 'res.zip')
    sources = [*(ROOT / 'android/java').rglob('*.java'), *(work / 'gen').rglob('*.java')]
    # -options: a newer JDK only says that Java 8 is old.
    run(java_home / 'bin' / f'javac{EXE}', '-source', '8', '-target', '8', '-Xlint:all,-options', '-Werror', '-encoding', 'utf-8',
        '-bootclasspath', f'{android_jar}{os.pathsep}{build_tools / "core-lambda-stubs.jar"}', '-d', work / 'classes', *sources)
    run(java, '-cp', build_tools / 'lib/d8.jar', 'com.android.tools.r8.D8', '--min-api', MIN_SDK, '--lib', android_jar,
        '--release' if a.release else '--debug', '--output', work / 'dex', *(work / 'classes').rglob('*.class'))

    with zipfile.ZipFile(work / 'base.apk', 'a') as apk:
        apk.write(work / 'dex/classes.dex', 'classes.dex', zipfile.ZIP_DEFLATED)
        # The licences, which the installer puts beside the program on Windows.
        for text in ('LICENSE', 'THIRD-PARTY-NOTICES.txt'):
            apk.write(ROOT / text, f'assets/{text}', zipfile.ZIP_DEFLATED)
        if so:
            # Stored, and aligned below, so that Android maps it straight out of the APK.
            apk.write(so, f'lib/{abi}/libnadavoria.so', zipfile.ZIP_STORED)
    out = OUT / ('nadavoria-java-only.apk' if a.java_only else 'nadavoria-room.apk' if a.room else 'nadavoria.apk')
    run(build_tools / f'zipalign{EXE}', '-f', '-P', '16', '4', work / 'base.apk', out)

    env = dict(os.environ)
    if not a.release:
        keystore = OUT / 'debug.keystore'
        # Android's customary debug password: it guards a key that only this computer's test builds carry.
        env['NADAVORIA_KEYSTORE_PASS'] = 'android'
        if not keystore.is_file():
            run(java_home / 'bin' / f'keytool{EXE}', '-genkeypair', '-keystore', keystore, '-storepass', 'android',
                '-alias', 'debug', '-keyalg', 'RSA', '-keysize', '2048', '-validity', '10000', '-dname', 'CN=Debug')
    run(java, '-jar', build_tools / 'lib/apksigner.jar', 'sign', '--ks', keystore,
        '--ks-pass', 'env:NADAVORIA_KEYSTORE_PASS', '--v4-signing-enabled', 'false', out, env=env)
    print(f'{out}  {name} ({code})  {out.stat().st_size / 1e6:.1f} MB')
    if a.install:
        run(home / f'platform-tools/adb{EXE}', 'install', '-r', out)

if __name__ == '__main__':
    main()
