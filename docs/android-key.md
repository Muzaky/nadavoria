# The key that signs the APK

Android takes an update only when it is signed with the same key as the app that is installed. **If the key or its
password is lost, nobody can update any more**: everybody would have to remove Nadavoria, and with it their sign-ins,
settings and downloads, and install it anew. Whoever gets the key can sign an app that installs over Nadavoria.

## Make it

Once, in a folder outside the repository, with `keytool` of any JDK (Android Studio brings one in its `jbr\bin`):

```powershell
keytool -genkeypair -keystore nadavoria.keystore -storetype PKCS12 -alias nadavoria -keyalg RSA -keysize 4096 -validity 10000 -dname "CN=Nadavoria"
```

It asks for a password; use a long one. Keep two copies of the file and the password in places that will not fail
together, such as a password manager and a disk that stays at home.

## Give it to GitHub

In the same folder, with the [GitHub CLI](https://cli.github.com):

```powershell
[Convert]::ToBase64String([IO.File]::ReadAllBytes("$PWD\nadavoria.keystore")) | gh secret set ANDROID_KEYSTORE --repo stakova/nadavoria
gh secret set ANDROID_KEYSTORE_PASSWORD --repo stakova/nadavoria   # asks for it
```

The same can be done on the repository's page under **Settings → Secrets and variables → Actions**. With both secrets
set, a pushed tag puts `nadavoria.apk` into the draft release; without them the release holds the Windows files only.

## Sign on this computer

```powershell
$env:NADAVORIA_KEYSTORE = "<folder>\nadavoria.keystore"
$env:NADAVORIA_KEYSTORE_PASS = Read-Host "Password"
python scripts/android.py --release
```
