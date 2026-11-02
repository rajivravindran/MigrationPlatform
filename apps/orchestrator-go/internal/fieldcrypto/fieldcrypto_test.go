package fieldcrypto

import (
	"bytes"
	"crypto/rand"
	"strings"
	"testing"
)

func key(t *testing.T) []byte {
	t.Helper()
	k := make([]byte, DEKSize)
	if _, err := rand.Read(k); err != nil {
		t.Fatal(err)
	}
	return k
}

func TestEncryptDecryptRoundTripsAndNamesTheVersion(t *testing.T) {
	dek := key(t)
	ct, err := Encrypt("pii-field-key", 3, dek, []byte("1234-5678-9012"))
	if err != nil {
		t.Fatal(err)
	}
	if !strings.HasPrefix(ct, "mpenc1:3:") || strings.Contains(ct, "1234") {
		t.Fatalf("ciphertext format: %s", ct)
	}
	if v, err := ParseVersion(ct); err != nil || v != 3 {
		t.Fatalf("version %d %v", v, err)
	}
	plain, err := Decrypt("pii-field-key", 3, dek, ct)
	if err != nil || string(plain) != "1234-5678-9012" {
		t.Fatalf("%q %v", plain, err)
	}
	again, _ := Encrypt("pii-field-key", 3, dek, []byte("1234-5678-9012"))
	if again == ct {
		t.Fatal("encryption must use a fresh nonce")
	}
}

// Rotation: each version has its own DEK; a ciphertext opens only under
// the DEK of the version it names, so old ciphertexts keep decrypting
// after a rotation as long as their version is kept.
func TestRotatedKeysDecryptByVersion(t *testing.T) {
	v1, v2 := key(t), key(t)
	old, _ := Encrypt("k", 1, v1, []byte("old"))
	cur, _ := Encrypt("k", 2, v2, []byte("new"))
	versions := map[int][]byte{1: v1, 2: v2}
	for ct, want := range map[string]string{old: "old", cur: "new"} {
		v, err := ParseVersion(ct)
		if err != nil {
			t.Fatal(err)
		}
		plain, err := Decrypt("k", v, versions[v], ct)
		if err != nil || string(plain) != want {
			t.Fatalf("%s: %q %v", ct, plain, err)
		}
	}
	if _, err := Decrypt("k", 1, v2, old); err == nil {
		t.Fatal("a ciphertext must not open under another version's key")
	}
	if _, err := Decrypt("k", 2, v2, old); err == nil {
		t.Fatal("a ciphertext must be decrypted with the version it names")
	}
}

func TestCiphertextIsBoundToKeyAndVersion(t *testing.T) {
	dek := key(t)
	ct, _ := Encrypt("pii", 1, dek, []byte("secret"))
	if _, err := Decrypt("other", 1, dek, ct); err == nil {
		t.Fatal("same bytes under another key name must not open (AAD)")
	}
	relabelled := strings.Replace(ct, "mpenc1:1:", "mpenc1:2:", 1)
	if _, err := Decrypt("pii", 2, dek, relabelled); err == nil {
		t.Fatal("a ciphertext relabelled to another version must not open (AAD)")
	}
	tampered := ct[:len(ct)-2] + "AA"
	if _, err := Decrypt("pii", 1, dek, tampered); err == nil {
		t.Fatal("tampered ciphertext must not open")
	}
	for _, bad := range []string{"", "plain", "mpenc1:x:abc", "mpenc1:0:abc", "mpenc1:1:!!", "mpenc1:1:YQ"} {
		if _, err := Decrypt("pii", 1, dek, bad); err == nil {
			t.Fatalf("%q must be refused", bad)
		}
	}
	if _, err := Encrypt("pii", 1, dek[:16], []byte("x")); err == nil {
		t.Fatal("short keys are refused")
	}
}

func TestErrorsNeverQuoteKeysOrValues(t *testing.T) {
	dek := key(t)
	ct, _ := Encrypt("pii", 1, dek, []byte("Sensitive-Value"))
	_, err := Decrypt("pii", 1, key(t), ct)
	if err == nil || strings.Contains(err.Error(), "Sensitive") || bytes.Contains([]byte(err.Error()), dek) {
		t.Fatalf("error leaks: %v", err)
	}
}

func TestVaultSealAndTokens(t *testing.T) {
	dek := key(t)
	sealed, nonce, err := SealRaw("mrn", 4, dek, []byte("MRN-0042"))
	if err != nil {
		t.Fatal(err)
	}
	plain, err := OpenRaw("mrn", 4, dek, sealed, nonce)
	if err != nil || string(plain) != "MRN-0042" {
		t.Fatalf("%q %v", plain, err)
	}
	if _, err := OpenRaw("mrn", 3, dek, sealed, nonce); err == nil {
		t.Fatal("a vault row opens only under its version")
	}

	tok, err := NewToken()
	if err != nil || !IsToken(tok) || !strings.HasPrefix(tok, "tok1_") || len(tok) != 31 {
		t.Fatalf("token %q %v", tok, err)
	}
	other, _ := NewToken()
	if other == tok {
		t.Fatal("tokens are random")
	}
	for _, bad := range []string{"", "tok1_", "tok1_ABCDEFGHIJKLMNOPQRSTUVWXYZ", "tok2_" + tok[5:], tok + "a", "tok1_0000000000000000000000000a"} {
		if IsToken(bad) {
			t.Fatalf("%q is not a token", bad)
		}
	}

	lookup := key(t)
	a, b := LookupHMAC(lookup, []byte("MRN-0042")), LookupHMAC(lookup, []byte("MRN-0042"))
	if !bytes.Equal(a, b) || bytes.Equal(a, LookupHMAC(lookup, []byte("MRN-0043"))) || bytes.Equal(a, LookupHMAC(key(t), []byte("MRN-0042"))) {
		t.Fatal("lookup HMAC must be stable per (key, plaintext) and differ otherwise")
	}
}

func TestPlaceholder(t *testing.T) {
	for op, want := range map[string]string{
		OpEncrypt: "<encrypted with pii-field-key>", OpDecrypt: "<decrypted with pii-field-key>",
		OpTokenize: "<tokenized with pii-field-key>", OpDetokenize: "<detokenized with pii-field-key>",
	} {
		if got := Placeholder(op, "pii-field-key"); got != want {
			t.Fatalf("%s: %s", op, got)
		}
	}
	if !IsOp("tokenize") || IsOp("hash") {
		t.Fatal("IsOp")
	}
}
