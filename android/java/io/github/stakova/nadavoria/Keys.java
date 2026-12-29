package io.github.stakova.nadavoria;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Log;
import java.io.IOException;
import java.security.GeneralSecurityException;
import java.security.Key;
import java.security.KeyStore;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.spec.GCMParameterSpec;

/** What DPAPI is on Windows: AES-GCM with a key that never leaves the phone's key store. IV in front. */
final class Keys {
    private static final String STORE = "AndroidKeyStore";
    private static final String NAME = "nadavoria";
    private static final String SCHEME = "AES/GCM/NoPadding";
    private static final int IV = 12;

    private Keys() {}

    private static synchronized Key key() throws GeneralSecurityException, IOException {
        KeyStore store = KeyStore.getInstance(STORE);
        store.load(null);
        Key key = store.getKey(NAME, null);
        if (key != null) {
            return key;
        }
        KeyGenerator make = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, STORE);
        make.init(new KeyGenParameterSpec.Builder(NAME,
                KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build());
        return make.generateKey();
    }

    /** null when it failed. */
    static byte[] seal(byte[] plain) {
        try {
            Cipher c = Cipher.getInstance(SCHEME);
            c.init(Cipher.ENCRYPT_MODE, key());
            byte[] iv = c.getIV();
            byte[] body = c.doFinal(plain);
            byte[] all = Arrays.copyOf(iv, iv.length + body.length);
            System.arraycopy(body, 0, all, iv.length, body.length);
            return all;
        } catch (GeneralSecurityException | IOException | RuntimeException e) {
            Log.w(Bridge.TAG, "could not seal", e);
            return null;
        }
    }

    /** null when it failed. */
    static byte[] unseal(byte[] sealed) {
        try {
            if (sealed.length <= IV) {
                return null;
            }
            Cipher c = Cipher.getInstance(SCHEME);
            c.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, sealed, 0, IV));
            return c.doFinal(sealed, IV, sealed.length - IV);
        } catch (GeneralSecurityException | IOException | RuntimeException e) {
            Log.w(Bridge.TAG, "could not unseal", e);
            return null;
        }
    }
}
