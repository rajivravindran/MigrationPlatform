// Package fieldcrypto implements the data-plane primitives behind $crypto
// field steps (BL-005): AES-256-GCM field encryption under a versioned
// organization data key, the token format of the tokenization vault, and
// the HMAC that lets the vault find a token for a plaintext without
// storing the plaintext.
//
// Ciphertext format (documented in docs/security.md):
//
//	mpenc1:<keyVersion>:<base64url, no padding, of nonce(12) || ciphertext || tag(16)>
//
// The additional authenticated data is "mpenc1:<keyRef>:<keyVersion>", so a
// ciphertext only opens under the key and version it names. Decrypt reads
// the version from the ciphertext, which is how rotated keys keep
// decrypting what earlier versions produced.
//
// Token format:
//
//	tok1_<26 lowercase base32 characters of 16 random bytes>
//
// A token carries no information about the plaintext or the key; the vault
// maps it back. Tokens are stable per (key, plaintext): the vault keys its
// rows by HMAC-SHA256(lookup key, plaintext), and the lookup key is a
// per-key secret that does not change on rotation.
package fieldcrypto

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base32"
	"encoding/base64"
	"errors"
	"fmt"
	"strconv"
	"strings"
)

// Operations a $crypto step may name.
const (
	OpEncrypt     = "encrypt"
	OpDecrypt     = "decrypt"
	OpTokenize    = "tokenize"
	OpDetokenize  = "detokenize"
	ciphertextTag = "mpenc1"
	tokenPrefix   = "tok1_"
	// DEKSize is the length of a data-encryption key and of the vault
	// lookup key.
	DEKSize = 32
)

// Ops lists the supported operations.
var Ops = []string{OpEncrypt, OpDecrypt, OpTokenize, OpDetokenize}

// IsOp reports whether op is a supported operation.
func IsOp(op string) bool {
	for _, o := range Ops {
		if o == op {
			return true
		}
	}
	return false
}

var b64 = base64.RawURLEncoding
var b32 = base32.StdEncoding.WithPadding(base32.NoPadding)

func aad(keyRef string, version int) []byte {
	return []byte(ciphertextTag + ":" + keyRef + ":" + strconv.Itoa(version))
}

func gcm(dek []byte) (cipher.AEAD, error) {
	if len(dek) != DEKSize {
		return nil, fmt.Errorf("data key must be %d bytes, got %d", DEKSize, len(dek))
	}
	block, err := aes.NewCipher(dek)
	if err != nil {
		return nil, err
	}
	return cipher.NewGCM(block)
}

// Encrypt seals plaintext under the given key version and returns the
// ciphertext string.
func Encrypt(keyRef string, version int, dek []byte, plaintext []byte) (string, error) {
	g, err := gcm(dek)
	if err != nil {
		return "", err
	}
	nonce := make([]byte, g.NonceSize())
	if _, err := rand.Read(nonce); err != nil {
		return "", err
	}
	sealed := g.Seal(nil, nonce, plaintext, aad(keyRef, version))
	out := make([]byte, 0, len(nonce)+len(sealed))
	out = append(out, nonce...)
	out = append(out, sealed...)
	return ciphertextTag + ":" + strconv.Itoa(version) + ":" + b64.EncodeToString(out), nil
}

// ErrNotCiphertext marks a value that is not in the documented format.
var ErrNotCiphertext = errors.New("value is not an mpenc1 ciphertext")

// ParseVersion returns the key version a ciphertext names.
func ParseVersion(ciphertext string) (int, error) {
	parts := strings.SplitN(ciphertext, ":", 3)
	if len(parts) != 3 || parts[0] != ciphertextTag {
		return 0, ErrNotCiphertext
	}
	v, err := strconv.Atoi(parts[1])
	if err != nil || v < 1 {
		return 0, ErrNotCiphertext
	}
	return v, nil
}

// Decrypt opens a ciphertext produced by Encrypt with the DEK of the
// version it names.
func Decrypt(keyRef string, version int, dek []byte, ciphertext string) ([]byte, error) {
	parts := strings.SplitN(ciphertext, ":", 3)
	if len(parts) != 3 || parts[0] != ciphertextTag {
		return nil, ErrNotCiphertext
	}
	if v, err := strconv.Atoi(parts[1]); err != nil || v != version {
		return nil, fmt.Errorf("ciphertext names key version %s, decrypting with %d", parts[1], version)
	}
	raw, err := b64.DecodeString(parts[2])
	if err != nil {
		return nil, ErrNotCiphertext
	}
	g, err := gcm(dek)
	if err != nil {
		return nil, err
	}
	if len(raw) < g.NonceSize()+g.Overhead() {
		return nil, ErrNotCiphertext
	}
	plain, err := g.Open(nil, raw[:g.NonceSize()], raw[g.NonceSize():], aad(keyRef, version))
	if err != nil {
		return nil, errors.New("ciphertext does not open under this key (wrong key, tampered, or produced elsewhere)")
	}
	return plain, nil
}

// SealRaw seals plaintext for vault storage: nonce and ciphertext||tag
// kept apart, same AAD as Encrypt so a vault row only opens under its
// key version.
func SealRaw(keyRef string, version int, dek []byte, plaintext []byte) (ciphertext, nonce []byte, err error) {
	g, err := gcm(dek)
	if err != nil {
		return nil, nil, err
	}
	nonce = make([]byte, g.NonceSize())
	if _, err := rand.Read(nonce); err != nil {
		return nil, nil, err
	}
	return g.Seal(nil, nonce, plaintext, aad(keyRef, version)), nonce, nil
}

// OpenRaw is the inverse of SealRaw.
func OpenRaw(keyRef string, version int, dek []byte, ciphertext, nonce []byte) ([]byte, error) {
	g, err := gcm(dek)
	if err != nil {
		return nil, err
	}
	plain, err := g.Open(nil, nonce, ciphertext, aad(keyRef, version))
	if err != nil {
		return nil, errors.New("vault row does not open under this key version")
	}
	return plain, nil
}

// NewToken returns a fresh random token.
func NewToken() (string, error) {
	raw := make([]byte, 16)
	if _, err := rand.Read(raw); err != nil {
		return "", err
	}
	return tokenPrefix + strings.ToLower(b32.EncodeToString(raw)), nil
}

// IsToken reports whether s has the token format.
func IsToken(s string) bool {
	if !strings.HasPrefix(s, tokenPrefix) || len(s) != len(tokenPrefix)+26 {
		return false
	}
	for _, c := range s[len(tokenPrefix):] {
		if !(c >= 'a' && c <= 'z' || c >= '2' && c <= '7') {
			return false
		}
	}
	return true
}

// LookupHMAC is the vault's lookup column for a plaintext.
func LookupHMAC(lookupKey []byte, plaintext []byte) []byte {
	m := hmac.New(sha256.New, lookupKey)
	m.Write(plaintext)
	return m.Sum(nil)
}

// Placeholder is the text previews and persisted request records show in
// place of a $crypto value. The same text is produced by the API's local
// preview (apps/api/src/routes/dry_run.rs).
func Placeholder(op, keyRef string) string {
	verb := op
	switch op {
	case OpEncrypt:
		verb = "encrypted"
	case OpDecrypt:
		verb = "decrypted"
	case OpTokenize:
		verb = "tokenized"
	case OpDetokenize:
		verb = "detokenized"
	}
	return "<" + verb + " with " + keyRef + ">"
}
