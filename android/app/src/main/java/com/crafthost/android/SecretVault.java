package com.crafthost.android;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.nio.charset.StandardCharsets;
import java.security.KeyStore;

import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Stores the Discord bot token in a private app file encrypted with an Android
 * Keystore key. The key never leaves the Keystore; the token is never logged
 * and never stored as plain text.
 */
public final class SecretVault {
    private static final String PREFS = "crafthost_secret_vault";
    private static final String KEY_ALIAS = "crafthost_discord_token";
    private static final String ENTRY = "discord_token";
    private static final String KEYSTORE = "AndroidKeyStore";
    private static final String TRANSFORMATION = "AES/GCM/NoPadding";

    private SecretVault() {}

    private static SecretKey key() throws Exception {
        KeyStore store = KeyStore.getInstance(KEYSTORE);
        store.load(null);
        if (store.containsAlias(KEY_ALIAS)) {
            return (SecretKey) store.getKey(KEY_ALIAS, null);
        }
        KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE);
        KeyGenParameterSpec spec = new KeyGenParameterSpec.Builder(
                KEY_ALIAS, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build();
        generator.init(spec);
        return generator.generateKey();
    }

    private static SharedPreferences prefs(Context context) {
        return context.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
    }

    /** Returns null on success, otherwise a short error text without the token. */
    public static String save(Context context, String token) {
        try {
            Cipher cipher = Cipher.getInstance(TRANSFORMATION);
            cipher.init(Cipher.ENCRYPT_MODE, key());
            byte[] encrypted = cipher.doFinal(token.getBytes(StandardCharsets.UTF_8));
            String value = Base64.encodeToString(cipher.getIV(), Base64.NO_WRAP)
                    + ":"
                    + Base64.encodeToString(encrypted, Base64.NO_WRAP);
            if (!prefs(context).edit().putString(ENTRY, value).commit()) {
                return "Android could not save the Discord token.";
            }
            return null;
        } catch (Throwable error) {
            return "Android Keystore could not encrypt the Discord token: "
                    + error.getClass().getSimpleName();
        }
    }

    /** Returns the saved token, or null when none is saved or it cannot be read. */
    public static String load(Context context) {
        try {
            String value = prefs(context).getString(ENTRY, null);
            if (value == null) return null;
            String[] parts = value.split(":", 2);
            if (parts.length != 2) return null;
            Cipher cipher = Cipher.getInstance(TRANSFORMATION);
            byte[] iv = Base64.decode(parts[0], Base64.NO_WRAP);
            byte[] encrypted = Base64.decode(parts[1], Base64.NO_WRAP);
            cipher.init(Cipher.DECRYPT_MODE, key(), new GCMParameterSpec(128, iv));
            byte[] plain = cipher.doFinal(encrypted);
            return new String(plain, StandardCharsets.UTF_8);
        } catch (Throwable error) {
            return null;
        }
    }

    public static void clear(Context context) {
        prefs(context).edit().remove(ENTRY).apply();
    }
}
