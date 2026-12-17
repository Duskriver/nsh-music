package io.github.duskriver.nshmusic;

import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/** The non-exportable key used for the local NetEase login. */
final class SessionKey {
    private SessionKey() {}

    // A missing key for an existing file must never cause a replacement.
    static byte[] transform(String service, String id, byte[] input, byte[] iv, boolean create)
            throws GeneralSecurityException, java.io.IOException {
        KeyStore store = KeyStore.getInstance("AndroidKeyStore");
        store.load(null);
        String alias = "nsh-secure-storage." + service;
        SecretKey key = (SecretKey) store.getKey(alias, null);
        if (key == null) {
            if (!create || iv.length != 0 || store.containsAlias(alias)) {
                throw new GeneralSecurityException("Missing session key");
            }
            KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore");
            generator.init(new KeyGenParameterSpec.Builder(alias,
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256).setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE).build());
            key = generator.generateKey();
        }
        Cipher cipher = Cipher.getInstance("AES/GCM/NoPadding");
        if (iv.length == 0) {
            cipher.init(Cipher.ENCRYPT_MODE, key);
        } else {
            cipher.init(Cipher.DECRYPT_MODE, key, new GCMParameterSpec(128, iv));
        }
        // Bind each ciphertext to the service and random session reference.
        byte[] app = service.getBytes(StandardCharsets.UTF_8);
        byte[] ref = id.getBytes(StandardCharsets.UTF_8);
        cipher.updateAAD(ByteBuffer.allocate(8 + app.length + ref.length)
            .putInt(app.length).put(app).putInt(ref.length).put(ref).array());
        byte[] output = cipher.doFinal(input);
        if (iv.length != 0) return output;
        byte[] nonce = cipher.getIV();
        if (nonce.length != 12) throw new GeneralSecurityException("Unexpected IV length");
        return ByteBuffer.allocate(12 + output.length).put(nonce).put(output).array();
    }
}
