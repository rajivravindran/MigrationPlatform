package activities

// $crypto values in CallEndpoint (BL-005).
//
// The workflow sends a request whose $crypto values are slots: a marker in
// the payload, URL or header, plus the operation, the key name and the
// input (template.CryptoSlot). This activity is the only place the
// platform touches a data key:
//
//  1. it loads the key of the job's organization by name from Postgres and
//     unwraps the version it needs with the master key (current version
//     for encrypt/tokenize, the version the ciphertext or vault row names
//     for decrypt/detokenize);
//  2. it computes each result and substitutes it into a copy of the request
//     that is used only for the HTTP send;
//  3. it removes decrypted values from the response and from every error
//     message before they leave the activity (unless the step sets
//     persistDecrypted), so they reach neither workflow history, the
//     operation ledger, job rows nor logs.
//
// The input the workflow sent (markers) is what the ledger hashes and what
// job rows record, so retries keep their idempotency key although every
// encryption uses a fresh nonce.

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net/url"
	"sort"
	"strings"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
	"go.temporal.io/sdk/temporal"

	"github.com/migration-platform/orchestrator/internal/fieldcrypto"
	"github.com/migration-platform/orchestrator/internal/security"
	"github.com/migration-platform/orchestrator/internal/template"
)

// Error types of $crypto resolution. Both are non-retryable and nothing is
// sent.
const (
	// ErrTypeCryptoKeyUnavailable: keyRef is missing, revoked, not the
	// job's organization's, or cannot be unwrapped.
	ErrTypeCryptoKeyUnavailable = "CryptoKeyUnavailable"
	// ErrTypeCryptoFailed: the input cannot be processed (not a ciphertext
	// or token of this key, tampered, malformed request).
	ErrTypeCryptoFailed = "CryptoFailed"
)

func cryptoUnavailable(format string, args ...any) error {
	return temporal.NewNonRetryableApplicationError(fmt.Sprintf(format, args...), ErrTypeCryptoKeyUnavailable, nil)
}

func cryptoFailed(format string, args ...any) error {
	return temporal.NewNonRetryableApplicationError(fmt.Sprintf(format, args...), ErrTypeCryptoFailed, nil)
}

// cryptoKeyMeta is a data key of the job's organization.
type cryptoKeyMeta struct {
	ID      int64
	Current int
}

// vaultRow is one tokenization vault entry.
type vaultRow struct {
	Token      string
	MAC        []byte
	Version    int
	Ciphertext []byte
	Nonce      []byte
}

// cryptoKeyStore reads data keys and the token vault. Unwrapped key bytes
// are returned to the caller and never cached by the store.
type cryptoKeyStore interface {
	key(ctx context.Context, jobID int64, name string) (cryptoKeyMeta, error)
	dek(ctx context.Context, keyID int64, name string, version int) ([]byte, error)
	lookupKey(ctx context.Context, keyID int64, name string) ([]byte, error)
	findToken(ctx context.Context, keyID int64, mac []byte) (string, bool, error)
	insertToken(ctx context.Context, keyID int64, row vaultRow) (bool, error)
	tokenRow(ctx context.Context, keyID int64, token string) (vaultRow, bool, error)
}

type pgCryptoStore struct {
	db        *pgxpool.Pool
	masterKey string
}

func (s pgCryptoStore) key(ctx context.Context, jobID int64, name string) (cryptoKeyMeta, error) {
	if s.db == nil {
		return cryptoKeyMeta{}, cryptoUnavailable("data keys are not configured on this worker")
	}
	var m cryptoKeyMeta
	var revoked bool
	err := s.db.QueryRow(ctx, `
        SELECT k.id, k.current_version, k.revoked_at IS NOT NULL
        FROM crypto_keys k JOIN jobs j ON j.org_id = k.org_id
        WHERE j.id = $1 AND k.name = $2`, jobID, name).Scan(&m.ID, &m.Current, &revoked)
	if errors.Is(err, pgx.ErrNoRows) {
		return m, cryptoUnavailable("data key %q is not available to this job's organization", name)
	}
	if err != nil {
		return m, fmt.Errorf("load data key: %w", err)
	}
	if revoked {
		return m, cryptoUnavailable("data key %q is revoked", name)
	}
	return m, nil
}

func (s pgCryptoStore) unwrap(name string, ct, nonce []byte) ([]byte, error) {
	plain, err := security.DecryptSecret(s.masterKey, ct, nonce)
	if err != nil || len(plain) != fieldcrypto.DEKSize {
		return nil, cryptoUnavailable("data key %q cannot be unwrapped with the configured master key", name)
	}
	return plain, nil
}

func (s pgCryptoStore) dek(ctx context.Context, keyID int64, name string, version int) ([]byte, error) {
	var ct, nonce []byte
	err := s.db.QueryRow(ctx, `SELECT ciphertext, nonce FROM crypto_key_versions WHERE key_id = $1 AND version = $2`,
		keyID, version).Scan(&ct, &nonce)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, cryptoFailed("data key %q has no version %d", name, version)
	}
	if err != nil {
		return nil, fmt.Errorf("load data key version: %w", err)
	}
	return s.unwrap(name, ct, nonce)
}

func (s pgCryptoStore) lookupKey(ctx context.Context, keyID int64, name string) ([]byte, error) {
	var ct, nonce []byte
	if err := s.db.QueryRow(ctx, `SELECT lookup_ciphertext, lookup_nonce FROM crypto_keys WHERE id = $1`, keyID).Scan(&ct, &nonce); err != nil {
		return nil, fmt.Errorf("load vault lookup key: %w", err)
	}
	return s.unwrap(name, ct, nonce)
}

func (s pgCryptoStore) findToken(ctx context.Context, keyID int64, mac []byte) (string, bool, error) {
	var tok string
	err := s.db.QueryRow(ctx, `SELECT token FROM crypto_tokens WHERE key_id = $1 AND plaintext_hmac = $2`, keyID, mac).Scan(&tok)
	if errors.Is(err, pgx.ErrNoRows) {
		return "", false, nil
	}
	if err != nil {
		return "", false, fmt.Errorf("read token vault: %w", err)
	}
	return tok, true, nil
}

// insertToken adds a vault row; false means a row for the same plaintext
// (or, improbably, the same token) already exists.
func (s pgCryptoStore) insertToken(ctx context.Context, keyID int64, r vaultRow) (bool, error) {
	tag, err := s.db.Exec(ctx, `
        INSERT INTO crypto_tokens (key_id, token, plaintext_hmac, key_version, ciphertext, nonce)
        VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT DO NOTHING`,
		keyID, r.Token, r.MAC, r.Version, r.Ciphertext, r.Nonce)
	if err != nil {
		return false, fmt.Errorf("write token vault: %w", err)
	}
	return tag.RowsAffected() == 1, nil
}

func (s pgCryptoStore) tokenRow(ctx context.Context, keyID int64, token string) (vaultRow, bool, error) {
	r := vaultRow{Token: token}
	err := s.db.QueryRow(ctx, `SELECT key_version, ciphertext, nonce FROM crypto_tokens WHERE key_id = $1 AND token = $2`,
		keyID, token).Scan(&r.Version, &r.Ciphertext, &r.Nonce)
	if errors.Is(err, pgx.ErrNoRows) {
		return r, false, nil
	}
	if err != nil {
		return r, false, fmt.Errorf("read token vault: %w", err)
	}
	return r, true, nil
}

// cryptoCall holds the keys one request needs, for the length of the
// request only. wipe zeroes them.
type cryptoCall struct {
	store  cryptoKeyStore
	jobID  int64
	keys   map[string]cryptoKeyMeta
	deks   map[string][]byte
	lookup map[int64][]byte
}

func (c *cryptoCall) meta(ctx context.Context, name string) (cryptoKeyMeta, error) {
	if m, ok := c.keys[name]; ok {
		return m, nil
	}
	m, err := c.store.key(ctx, c.jobID, name)
	if err != nil {
		return m, err
	}
	c.keys[name] = m
	return m, nil
}

func (c *cryptoCall) dek(ctx context.Context, name string, m cryptoKeyMeta, version int) ([]byte, error) {
	k := fmt.Sprintf("%d:%d", m.ID, version)
	if d, ok := c.deks[k]; ok {
		return d, nil
	}
	d, err := c.store.dek(ctx, m.ID, name, version)
	if err != nil {
		return nil, err
	}
	c.deks[k] = d
	return d, nil
}

func (c *cryptoCall) wipe() {
	for _, d := range c.deks {
		for i := range d {
			d[i] = 0
		}
	}
	for _, d := range c.lookup {
		for i := range d {
			d[i] = 0
		}
	}
}

// plainBytes is the text a value is encrypted or tokenized as: strings as
// they are, anything else as its JSON text.
func plainBytes(v any) ([]byte, error) {
	if s, ok := v.(string); ok {
		return []byte(s), nil
	}
	return json.Marshal(v)
}

// result computes one slot. A null input gives a null result.
func (c *cryptoCall) result(ctx context.Context, s template.CryptoSlot) (any, error) {
	m, err := c.meta(ctx, s.KeyRef)
	if err != nil {
		return nil, err
	}
	switch s.Op {
	case fieldcrypto.OpEncrypt:
		if s.Value == nil {
			return nil, nil
		}
		plain, err := plainBytes(s.Value)
		if err != nil {
			return nil, cryptoFailed("%s: value cannot be encrypted", s.Location)
		}
		dek, err := c.dek(ctx, s.KeyRef, m, m.Current)
		if err != nil {
			return nil, err
		}
		ct, err := fieldcrypto.Encrypt(s.KeyRef, m.Current, dek, plain)
		if err != nil {
			return nil, fmt.Errorf("%s: encrypt: %w", s.Location, err)
		}
		return ct, nil
	case fieldcrypto.OpDecrypt:
		if s.Value == nil {
			return nil, nil
		}
		text, ok := s.Value.(string)
		if !ok {
			return nil, cryptoFailed("%s: decrypt needs a ciphertext (text), got %T", s.Location, s.Value)
		}
		version, err := fieldcrypto.ParseVersion(text)
		if err != nil {
			return nil, cryptoFailed("%s: the value is not a ciphertext produced by this platform", s.Location)
		}
		dek, err := c.dek(ctx, s.KeyRef, m, version)
		if err != nil {
			return nil, err
		}
		plain, err := fieldcrypto.Decrypt(s.KeyRef, version, dek, text)
		if err != nil {
			return nil, cryptoFailed("%s: %v", s.Location, err)
		}
		return string(plain), nil
	case fieldcrypto.OpTokenize:
		if s.Value == nil {
			return nil, nil
		}
		plain, err := plainBytes(s.Value)
		if err != nil {
			return nil, cryptoFailed("%s: value cannot be tokenized", s.Location)
		}
		return c.tokenize(ctx, s, m, plain)
	case fieldcrypto.OpDetokenize:
		if s.Value == nil {
			return nil, nil
		}
		tok, ok := s.Value.(string)
		if !ok || !fieldcrypto.IsToken(tok) {
			return nil, cryptoFailed("%s: the value is not a token", s.Location)
		}
		row, found, err := c.store.tokenRow(ctx, m.ID, tok)
		if err != nil {
			return nil, err
		}
		if !found {
			return nil, cryptoFailed("%s: the token is not in the vault of data key %q", s.Location, s.KeyRef)
		}
		dek, err := c.dek(ctx, s.KeyRef, m, row.Version)
		if err != nil {
			return nil, err
		}
		plain, err := fieldcrypto.OpenRaw(s.KeyRef, row.Version, dek, row.Ciphertext, row.Nonce)
		if err != nil {
			return nil, cryptoFailed("%s: %v", s.Location, err)
		}
		return string(plain), nil
	}
	return nil, cryptoFailed("%s: $crypto op %q is not supported", s.Location, s.Op)
}

// lookupKey returns the key's vault lookup key (the HMAC key that never
// rotates), loading it once per request.
func (c *cryptoCall) lookupKey(ctx context.Context, name string, m cryptoKeyMeta) ([]byte, error) {
	if lk, ok := c.lookup[m.ID]; ok {
		return lk, nil
	}
	lk, err := c.store.lookupKey(ctx, m.ID, name)
	if err != nil {
		return nil, err
	}
	c.lookup[m.ID] = lk
	return lk, nil
}

// fingerprint is a keyed digest of the value a slot protects or reveals:
// the input for encrypt/tokenize (their output is random or derived), the
// result for decrypt/detokenize (what is actually sent). It is keyed with
// the data key's lookup key, so it reveals nothing about a low-entropy
// value to whoever sees the idempotency key.
func (c *cryptoCall) fingerprint(ctx context.Context, s template.CryptoSlot, result any) ([]byte, error) {
	m, err := c.meta(ctx, s.KeyRef)
	if err != nil {
		return nil, err
	}
	lk, err := c.lookupKey(ctx, s.KeyRef, m)
	if err != nil {
		return nil, err
	}
	v := s.Value
	if s.Op == fieldcrypto.OpDecrypt || s.Op == fieldcrypto.OpDetokenize {
		v = result
	}
	plain, err := plainBytes(v)
	if err != nil {
		return nil, cryptoFailed("%s: value cannot be fingerprinted", s.Location)
	}
	return fieldcrypto.LookupHMAC(lk, plain), nil
}

// tokenize returns the vault's token for plain, adding one when the
// plaintext has none. Concurrent first tokenizations of one plaintext
// converge on the row that was inserted first.
func (c *cryptoCall) tokenize(ctx context.Context, s template.CryptoSlot, m cryptoKeyMeta, plain []byte) (string, error) {
	lk, err := c.lookupKey(ctx, s.KeyRef, m)
	if err != nil {
		return "", err
	}
	mac := fieldcrypto.LookupHMAC(lk, plain)
	if tok, found, err := c.store.findToken(ctx, m.ID, mac); err != nil || found {
		return tok, err
	}
	dek, err := c.dek(ctx, s.KeyRef, m, m.Current)
	if err != nil {
		return "", err
	}
	for attempt := 0; attempt < 3; attempt++ {
		tok, err := fieldcrypto.NewToken()
		if err != nil {
			return "", err
		}
		ct, nonce, err := fieldcrypto.SealRaw(s.KeyRef, m.Current, dek, plain)
		if err != nil {
			return "", err
		}
		inserted, err := c.store.insertToken(ctx, m.ID, vaultRow{Token: tok, MAC: mac, Version: m.Current, Ciphertext: ct, Nonce: nonce})
		if err != nil {
			return "", err
		}
		if inserted {
			return tok, nil
		}
		if existing, found, err := c.store.findToken(ctx, m.ID, mac); err != nil || found {
			return existing, err
		}
	}
	return "", errors.New("token vault: could not store a token")
}

// applyCrypto resolves the request's $crypto slots and returns the request
// to send, plus the scrubber for what comes back.
func (a *Activities) applyCrypto(ctx context.Context, in CallEndpointInput) (CallEndpointInput, *cryptoScrubber, error) {
	scrub := &cryptoScrubber{}
	if len(in.Crypto) == 0 {
		return in, scrub, nil
	}
	if a.cryptoKeys == nil {
		return in, scrub, cryptoUnavailable("data keys are not configured on this worker")
	}
	if err := template.CheckCryptoMarkers(in.Payload, in.URL, in.Headers, in.Crypto); err != nil {
		return in, scrub, cryptoFailed("%v", err)
	}
	call := &cryptoCall{store: a.cryptoKeys, jobID: in.JobID, keys: map[string]cryptoKeyMeta{},
		deks: map[string][]byte{}, lookup: map[int64][]byte{}}
	defer call.wipe()

	results := make(map[string]any, len(in.Crypto))
	// The rendered request carries markers, so its idempotency key does not
	// change when a protected value does (a corrected source field, for
	// example). Fold a keyed fingerprint of every protected value into the
	// key sent and the ledger's intent, so a changed value is a new intent
	// (ADR 0003) and an unchanged one replays.
	intent := sha256.New()
	intent.Write([]byte(in.IdempotencyKey))
	for _, s := range in.Crypto {
		if !fieldcrypto.IsOp(s.Op) || s.KeyRef == "" {
			return in, scrub, cryptoFailed("%s: malformed $crypto value", s.Location)
		}
		v, err := call.result(ctx, s)
		if err != nil {
			return in, scrub, err
		}
		fp, err := call.fingerprint(ctx, s, v)
		if err != nil {
			return in, scrub, err
		}
		intent.Write([]byte("|" + s.Marker + "|" + s.Op + "|" + s.KeyRef + "|"))
		intent.Write(fp)
		results[s.Marker] = v
		if (s.Op == fieldcrypto.OpDecrypt || s.Op == fieldcrypto.OpDetokenize) && !s.PersistDecrypted {
			if text, ok := v.(string); ok {
				scrub.add(text, s.Placeholder())
			}
		}
	}

	send := in
	send.Crypto = nil
	sum := intent.Sum(nil)
	send.IdempotencyKey = hex.EncodeToString(sum[:16])
	send.intentKey = send.IdempotencyKey
	if payload, ok := template.ReplaceMarkers(in.Payload, in.Crypto, func(s template.CryptoSlot) any {
		return results[s.Marker]
	}).(map[string]any); ok {
		send.Payload = payload
	}
	send.Headers = make(map[string]string, len(in.Headers))
	for k, v := range in.Headers {
		send.Headers[k] = v
	}
	for _, s := range in.Crypto {
		text, _ := results[s.Marker].(string)
		switch s.Target {
		case template.TargetPath:
			send.URL = strings.Replace(send.URL, s.Marker, url.PathEscape(text), 1)
		case template.TargetQuery:
			send.URL = strings.Replace(send.URL, s.Marker, url.QueryEscape(text), 1)
		case template.TargetHeader:
			send.Headers[s.Name] = text
		}
	}
	return send, scrub, nil
}

// cryptoScrubber replaces decrypted values in what leaves CallEndpoint
// (response body, error messages) with their placeholder. Values of four
// characters or more are removed wherever they occur (as typed,
// URL-escaped and JSON-escaped); shorter ones only where they are a whole
// JSON value, so a two-digit value does not mangle unrelated text.
type cryptoScrubber struct {
	items []scrubItem
}

type scrubItem struct {
	exact       string
	forms       []string
	placeholder string
}

const minScrubLen = 4

func (s *cryptoScrubber) add(plain, placeholder string) {
	if plain == "" {
		return
	}
	seen := map[string]bool{}
	var forms []string
	add := func(f string) {
		if len(f) >= minScrubLen && !seen[f] {
			seen[f] = true
			forms = append(forms, f)
		}
	}
	add(plain)
	add(url.PathEscape(plain))
	add(url.QueryEscape(plain))
	if b, err := json.Marshal(plain); err == nil {
		add(string(b[1 : len(b)-1]))
	}
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	if enc.Encode(plain) == nil {
		b := bytes.TrimSpace(buf.Bytes())
		add(string(b[1 : len(b)-1]))
	}
	// Longest first, so a value is not left half-replaced by a shorter one.
	sort.Slice(forms, func(i, j int) bool { return len(forms[i]) > len(forms[j]) })
	s.items = append(s.items, scrubItem{exact: plain, forms: forms, placeholder: placeholder})
}

func (s *cryptoScrubber) active() bool { return s != nil && len(s.items) > 0 }

// text scrubs a message.
func (s *cryptoScrubber) text(msg string) string {
	if !s.active() {
		return msg
	}
	for _, it := range s.items {
		for _, f := range it.forms {
			msg = strings.ReplaceAll(msg, f, it.placeholder)
		}
	}
	return msg
}

// json scrubs a response body. A JSON body is walked (strings and numbers);
// anything else is scrubbed as text.
func (s *cryptoScrubber) json(raw []byte) []byte {
	if !s.active() || len(raw) == 0 {
		return raw
	}
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	var doc any
	if err := dec.Decode(&doc); err != nil || dec.More() {
		return []byte(s.text(string(raw)))
	}
	changed := false
	var walk func(any) any
	walk = func(v any) any {
		switch x := v.(type) {
		case map[string]any:
			for k, vv := range x {
				x[k] = walk(vv)
			}
		case []any:
			for i, vv := range x {
				x[i] = walk(vv)
			}
		case string:
			for _, it := range s.items {
				if x == it.exact {
					changed = true
					return it.placeholder
				}
			}
			if y := s.text(x); y != x {
				changed = true
				return y
			}
		case json.Number:
			for _, it := range s.items {
				if string(x) == it.exact {
					changed = true
					return it.placeholder
				}
			}
		}
		return v
	}
	doc = walk(doc)
	if !changed {
		return raw
	}
	out, err := json.Marshal(doc)
	if err != nil {
		return []byte(s.text(string(raw)))
	}
	return out
}

// result scrubs a send result before anything reads it.
func (s *cryptoScrubber) result(r *sendResult) {
	if !s.active() {
		return
	}
	if len(r.raw) > 0 {
		if clean := s.json(r.raw); !bytes.Equal(clean, r.raw) {
			r.raw = clean
			r.body = safeJSON(r.raw)
		}
	}
	if r.err != nil {
		if msg := s.text(r.err.Error()); msg != r.err.Error() {
			r.err = errors.New(msg)
		}
	}
}

// output scrubs the activity result (the last line of defence: the body
// and error were scrubbed at the source already).
func (s *cryptoScrubber) output(out CallEndpointOutput) CallEndpointOutput {
	if !s.active() {
		return out
	}
	out.Error = s.text(out.Error)
	// A business-key conflict quotes destination ids from the receipt.
	out.KeyConflict = s.text(out.KeyConflict)
	if len(out.Body) > 0 {
		out.Body = json.RawMessage(s.json(out.Body))
	}
	return out
}

// err scrubs a returned error, keeping its Temporal type and retry policy.
func (s *cryptoScrubber) err(err error) error {
	if !s.active() || err == nil {
		return err
	}
	msg := s.text(err.Error())
	if msg == err.Error() {
		return err
	}
	var appErr *temporal.ApplicationError
	if errors.As(err, &appErr) {
		return temporal.NewApplicationErrorWithOptions(s.text(appErr.Message()), appErr.Type(), temporal.ApplicationErrorOptions{
			NonRetryable: appErr.NonRetryable(), NextRetryDelay: appErr.NextRetryDelay(),
		})
	}
	return errors.New(msg)
}
