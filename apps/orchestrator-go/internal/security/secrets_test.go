package security

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"io"
	"testing"

	"github.com/stretchr/testify/require"
)

func TestDecryptSecretRoundtrip(t *testing.T) {
	master := "dev-master-key-change-me-000000000000000000000000"
	key, err := decodeMasterKey(master)
	require.NoError(t, err)

	block, err := aes.NewCipher(key)
	require.NoError(t, err)
	gcm, err := cipher.NewGCM(block)
	require.NoError(t, err)
	nonce := make([]byte, gcm.NonceSize())
	_, err = io.ReadFull(rand.Reader, nonce)
	require.NoError(t, err)
	ct := gcm.Seal(nil, nonce, []byte("sftp-password"), nil)

	plain, err := DecryptSecret(master, ct, nonce)
	require.NoError(t, err)
	require.Equal(t, "sftp-password", string(plain))
}

// seal encrypts like the API's MasterKey.
func seal(t *testing.T, master, plain string) (ct, nonce []byte) {
	t.Helper()
	key, err := decodeMasterKey(master)
	require.NoError(t, err)
	block, err := aes.NewCipher(key)
	require.NoError(t, err)
	gcm, err := cipher.NewGCM(block)
	require.NoError(t, err)
	nonce = make([]byte, gcm.NonceSize())
	_, err = io.ReadFull(rand.Reader, nonce)
	require.NoError(t, err)
	return gcm.Seal(nil, nonce, []byte(plain), nil), nonce
}

// During a rotation values wrapped with either key open; once the previous
// key is gone only the current one works.
func TestMasterKeysFallBackToPrevious(t *testing.T) {
	const oldKey = "dev-master-key-change-me-000000000000000000000000"
	const newKey = "another-master-key-another-master-key-0000"
	oldCT, oldNonce := seal(t, oldKey, "wrapped-with-old")
	newCT, newNonce := seal(t, newKey, "wrapped-with-new")

	rotating := MasterKeys{Current: newKey, Previous: oldKey}
	plain, err := rotating.Decrypt(oldCT, oldNonce)
	require.NoError(t, err)
	require.Equal(t, "wrapped-with-old", string(plain))
	plain, err = rotating.Decrypt(newCT, newNonce)
	require.NoError(t, err)
	require.Equal(t, "wrapped-with-new", string(plain))

	currentOnly := MasterKeys{Current: newKey}
	_, err = currentOnly.Decrypt(oldCT, oldNonce)
	require.Error(t, err)
	plain, err = currentOnly.Decrypt(newCT, newNonce)
	require.NoError(t, err)
	require.Equal(t, "wrapped-with-new", string(plain))

	// A value under neither key reports the current key's error.
	_, err = MasterKeys{Current: newKey, Previous: "a-third-key-a-third-key-a-third-key"}.Decrypt(oldCT, oldNonce)
	require.ErrorContains(t, err, "aes-gcm decrypt")
}

func TestDecodeMasterKeyRejectsShort(t *testing.T) {
	_, err := decodeMasterKey("short")
	require.Error(t, err)
}
