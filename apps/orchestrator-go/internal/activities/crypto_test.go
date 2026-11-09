package activities

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"testing"

	"github.com/migration-platform/orchestrator/internal/fieldcrypto"
	"github.com/migration-platform/orchestrator/internal/template"
)

// memCryptoStore mirrors pgCryptoStore in memory.
type memCryptoStore struct {
	mu     sync.Mutex
	keys   map[string]*memKey
	tokens map[int64]map[string]vaultRow // key id -> token -> row
	reads  int
}

type memKey struct {
	id       int64
	current  int
	revoked  bool
	versions map[int][]byte
	lookup   []byte
}

func randomKey(t *testing.T) []byte {
	t.Helper()
	k := make([]byte, fieldcrypto.DEKSize)
	if _, err := rand.Read(k); err != nil {
		t.Fatal(err)
	}
	return k
}

func newMemCryptoStore() *memCryptoStore {
	return &memCryptoStore{keys: map[string]*memKey{}, tokens: map[int64]map[string]vaultRow{}}
}

func (m *memCryptoStore) create(t *testing.T, name string) *memKey {
	k := &memKey{id: int64(len(m.keys) + 1), current: 1, versions: map[int][]byte{1: randomKey(t)}, lookup: randomKey(t)}
	m.keys[name] = k
	return k
}

func (m *memCryptoStore) rotate(t *testing.T, name string) {
	k := m.keys[name]
	k.current++
	k.versions[k.current] = randomKey(t)
}

func (m *memCryptoStore) byID(id int64) *memKey {
	for _, k := range m.keys {
		if k.id == id {
			return k
		}
	}
	return nil
}

func (m *memCryptoStore) key(_ context.Context, _ int64, name string) (cryptoKeyMeta, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	m.reads++
	k, ok := m.keys[name]
	if !ok {
		return cryptoKeyMeta{}, cryptoUnavailable("data key %q is not available to this job's organization", name)
	}
	if k.revoked {
		return cryptoKeyMeta{}, cryptoUnavailable("data key %q is revoked", name)
	}
	return cryptoKeyMeta{ID: k.id, Current: k.current}, nil
}

func (m *memCryptoStore) dek(_ context.Context, id int64, name string, version int) ([]byte, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	d, ok := m.byID(id).versions[version]
	if !ok {
		return nil, cryptoFailed("data key %q has no version %d", name, version)
	}
	return append([]byte(nil), d...), nil
}

func (m *memCryptoStore) lookupKey(_ context.Context, id int64, _ string) ([]byte, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	return append([]byte(nil), m.byID(id).lookup...), nil
}

func (m *memCryptoStore) findToken(_ context.Context, id int64, mac []byte) (string, bool, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	for tok, r := range m.tokens[id] {
		if bytes.Equal(r.MAC, mac) {
			return tok, true, nil
		}
	}
	return "", false, nil
}

func (m *memCryptoStore) insertToken(_ context.Context, id int64, r vaultRow) (bool, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.tokens[id] == nil {
		m.tokens[id] = map[string]vaultRow{}
	}
	for _, e := range m.tokens[id] {
		if bytes.Equal(e.MAC, r.MAC) {
			return false, nil
		}
	}
	m.tokens[id][r.Token] = r
	return true, nil
}

func (m *memCryptoStore) tokenRow(_ context.Context, id int64, tok string) (vaultRow, bool, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	r, ok := m.tokens[id][tok]
	return r, ok, nil
}

type capturedRequest struct {
	method, path, rawQuery string
	header                 http.Header
	body                   []byte
}

// cryptoFixture is a destination that records requests and answers with
// respond(request).
type cryptoFixture struct {
	*endpointFixture
	store *memCryptoStore
	mu    sync.Mutex
	got   []capturedRequest
}

func newCryptoFixture(t *testing.T, respond func(w http.ResponseWriter, r capturedRequest)) *cryptoFixture {
	cf := &cryptoFixture{store: newMemCryptoStore()}
	cf.endpointFixture = newEndpointFixture(t, func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		c := capturedRequest{method: r.Method, path: r.URL.EscapedPath(), rawQuery: r.URL.RawQuery, header: r.Header.Clone(), body: body}
		cf.mu.Lock()
		cf.got = append(cf.got, c)
		cf.mu.Unlock()
		respond(w, c)
	})
	cf.a.cryptoKeys = cf.store
	return cf
}

func slot(n int, target, name, location, op, key string, value any) template.CryptoSlot {
	return template.CryptoSlot{Marker: template.Marker(n), Target: target, Name: name, Location: location, Op: op, KeyRef: key, Value: value}
}

// dump is everything CallEndpoint hands back to Temporal (and so to
// workflow history) plus what the ledger recorded.
func (cf *cryptoFixture) dump(out CallEndpointOutput, err error) string {
	raw, _ := json.Marshal(out)
	var b strings.Builder
	b.Write(raw)
	if err != nil {
		b.WriteString(err.Error())
	}
	for _, f := range cf.ledger.finished {
		b.Write(f.Receipt)
		b.WriteString(f.Error)
	}
	return b.String()
}

func keyForms(dek []byte) []string {
	return []string{string(dek), hex.EncodeToString(dek), base64.StdEncoding.EncodeToString(dek), base64.RawURLEncoding.EncodeToString(dek)}
}

func assertAbsent(t *testing.T, dump string, secrets ...string) {
	t.Helper()
	for _, s := range secrets {
		if s != "" && strings.Contains(dump, s) {
			t.Fatalf("%q leaked into the activity result or ledger:\n%s", s, dump)
		}
	}
}

func TestCallEndpointEncryptsAndTokenizesInTheActivity(t *testing.T) {
	cf := newCryptoFixture(t, func(w http.ResponseWriter, _ capturedRequest) {
		w.WriteHeader(201)
		_, _ = io.WriteString(w, `{"id":"p1"}`)
	})
	pii := cf.store.create(t, "pii-field-key")
	cf.store.create(t, "mrn-vault")

	in := cf.input("POST")
	in.Payload = map[string]any{"id": "p1", "aadhaar": template.Marker(0), "mrn": template.Marker(1)}
	in.Headers = map[string]string{"X-Subject": template.Marker(2)}
	in.Crypto = []template.CryptoSlot{
		slot(0, template.TargetBody, "", "aadhaar", "encrypt", "pii-field-key", "1234-5678-9012"),
		slot(1, template.TargetBody, "", "mrn", "tokenize", "mrn-vault", "MRN-0042"),
		slot(2, template.TargetHeader, "X-Subject", "headers.X-Subject", "tokenize", "mrn-vault", "MRN-0042"),
	}
	out, err := cf.call(in)
	if err != nil || !out.Succeeded {
		t.Fatalf("%+v %v", out, err)
	}
	req := cf.got[0]
	var sent map[string]any
	_ = json.Unmarshal(req.body, &sent)
	ct, _ := sent["aadhaar"].(string)
	if !strings.HasPrefix(ct, "mpenc1:1:") || strings.Contains(string(req.body), "1234-5678") {
		t.Fatalf("aadhaar must be sent encrypted: %s", req.body)
	}
	plain, err := fieldcrypto.Decrypt("pii-field-key", 1, pii.versions[1], ct)
	if err != nil || string(plain) != "1234-5678-9012" {
		t.Fatalf("ciphertext does not open with the key: %q %v", plain, err)
	}
	tok, _ := sent["mrn"].(string)
	if !fieldcrypto.IsToken(tok) || req.header.Get("X-Subject") != tok {
		t.Fatalf("one plaintext, one token: body %q header %q", tok, req.header.Get("X-Subject"))
	}
	if strings.Contains(string(req.body), template.MarkerPrefix) || strings.Contains(req.header.Get("X-Subject"), template.MarkerPrefix) {
		t.Fatal("markers must never reach the destination")
	}
	assertAbsent(t, cf.dump(out, err), keyForms(pii.versions[1])...)
	if len(cf.store.tokens[2]) != 1 {
		t.Fatalf("vault rows %d, want 1", len(cf.store.tokens[2]))
	}
}

// The rendered request carries markers, so a protected value changing
// (a corrected source field) would not change the payload. The activity
// folds a keyed fingerprint of the values into the idempotency key and the
// ledger intent: a retry of the same value replays, a changed value is a
// new intent (ADR 0003), and the key reveals nothing about the value.
func TestCryptoValuesTakePartInTheIdempotencyKey(t *testing.T) {
	cf := newCryptoFixture(t, func(w http.ResponseWriter, _ capturedRequest) { w.WriteHeader(201) })
	cf.store.create(t, "pii")
	request := func(aadhaar string) CallEndpointInput {
		in := cf.input("POST")
		in.IdempotencyHeader = "Idempotency-Key"
		in.Payload = map[string]any{"aadhaar": template.Marker(0)}
		in.Crypto = []template.CryptoSlot{slot(0, template.TargetBody, "", "aadhaar", "encrypt", "pii", aadhaar)}
		return in
	}
	sentKey := func(i int) string { return cf.got[i].header.Get("Idempotency-Key") }

	if _, err := cf.call(request("1234-5678-9012")); err != nil {
		t.Fatal(err)
	}
	key := sentKey(0)
	if len(key) != 32 || key == "k1" {
		t.Fatalf("effective key %q", key)
	}
	unkeyed := sha256.Sum256([]byte("k1" + "1234-5678-9012"))
	if strings.Contains(key, hex.EncodeToString(unkeyed[:16])) {
		t.Fatal("the key must not be an unkeyed hash of the value")
	}
	if got := cf.ledger.ops[opKey(operationRef{JobID: 7, RowIndex: 3})].PayloadSHA256; got == payloadDigest(request("x").Payload, true) {
		t.Fatal("the ledger intent includes the protected values")
	}

	// The same value again (a redelivery or plain retry): replayed, not sent.
	out, err := cf.call(request("1234-5678-9012"))
	if err != nil || !out.Replayed || cf.hits.Load() != 1 {
		t.Fatalf("same value must replay: %+v %v hits=%d", out, err, cf.hits.Load())
	}

	// A corrected value is a new intent: refused after success, as for any
	// changed payload, and it would be sent under a different key.
	out, err = cf.call(request("1234-5678-0000"))
	if err != nil || out.Outcome != CallUnresolved || !strings.Contains(out.Error, "payload changed") {
		t.Fatalf("changed value: %+v %v", out, err)
	}
	if cf.hits.Load() != 1 {
		t.Fatal("nothing is sent for an unresolved intent")
	}
	// After rotation the same value keeps its key (the fingerprint key does
	// not rotate), so retries across a rotation still replay.
	cf.store.rotate(t, "pii")
	if out, err := cf.call(request("1234-5678-9012")); err != nil || out.Outcome != CallUnresolved {
		// The operation now records the corrected intent; the original
		// value is again a change. What matters is that it is not sent.
		t.Fatalf("after rotation: %+v %v", out, err)
	}
	if cf.hits.Load() != 1 {
		t.Fatal("still nothing sent")
	}

	// Another row with the same value gets an unrelated key: equal values
	// are not linkable through the header.
	other := request("1234-5678-9012")
	other.RowIndex, other.IdempotencyKey = 4, "k4"
	if _, err := cf.call(other); err != nil {
		t.Fatal(err)
	}
	if sentKey(1) == key || len(sentKey(1)) != 32 {
		t.Fatalf("keys %q %q", key, sentKey(1))
	}
}

// Step 2 of the acceptance sketch: a value decrypted from step 1's
// response goes into the path; the plaintext and the key stay inside the
// activity, including when the destination echoes the value.
func TestCallEndpointDecryptsIntoThePathAndScrubsTheEcho(t *testing.T) {
	const account = "ACC 778899/X"
	cf := newCryptoFixture(t, func(w http.ResponseWriter, r capturedRequest) {
		decoded, _ := url.PathUnescape(strings.TrimPrefix(r.path, "/accounts/"))
		w.WriteHeader(200)
		_ = json.NewEncoder(w).Encode(map[string]any{"account": decoded, "note": "updated " + decoded, "n": 1})
	})
	cf.store.create(t, "partner-wrap")
	v1 := cf.store.keys["partner-wrap"].versions[1]
	old, _ := fieldcrypto.Encrypt("partner-wrap", 1, v1, []byte(account))
	cf.store.rotate(t, "partner-wrap") // the ciphertext predates the rotation

	in := cf.input("PUT")
	in.URL = cf.srv.URL + "/accounts/" + template.Marker(0)
	in.Crypto = []template.CryptoSlot{slot(0, template.TargetPath, "accountId", "pathParams.accountId", "decrypt", "partner-wrap", old)}
	out, err := cf.call(in)
	if err != nil || !out.Succeeded {
		t.Fatalf("%+v %v", out, err)
	}
	if got := cf.got[0].path; got != "/accounts/"+url.PathEscape(account) {
		t.Fatalf("path %s", got)
	}
	var body map[string]any
	_ = json.Unmarshal(out.Body, &body)
	if body["account"] != "<decrypted with partner-wrap>" || body["note"] != "updated <decrypted with partner-wrap>" || body["n"] != float64(1) {
		t.Fatalf("echo must be scrubbed: %s", out.Body)
	}
	k := cf.store.keys["partner-wrap"]
	assertAbsent(t, cf.dump(out, err), append(keyForms(k.versions[1]), append(keyForms(k.versions[2]), account, url.PathEscape(account))...)...)

	// persistDecrypted keeps the destination's response as it came.
	in.Crypto[0].PersistDecrypted = true
	in.IdempotencyKey = "k2"
	in.RowIndex = 4
	out, err = cf.call(in)
	if err != nil || !strings.Contains(string(out.Body), "ACC 778899") {
		t.Fatalf("persistDecrypted: %s %v", out.Body, err)
	}
}

func TestCallEndpointScrubsRefusalsAndTransportErrors(t *testing.T) {
	const secret = "4111-1111-1111-1111"
	cf := newCryptoFixture(t, func(w http.ResponseWriter, r capturedRequest) {
		w.WriteHeader(422)
		_, _ = fmt.Fprintf(w, "card %s rejected", r.body)
	})
	cf.store.create(t, "cards")
	ct, _ := fieldcrypto.Encrypt("cards", 1, cf.store.keys["cards"].versions[1], []byte(secret))
	in := cf.input("POST")
	in.Payload = map[string]any{"card": template.Marker(0)}
	in.Crypto = []template.CryptoSlot{slot(0, template.TargetBody, "", "card", "decrypt", "cards", ct)}
	out, err := cf.call(in)
	if err != nil || out.Outcome != CallFailed || !strings.Contains(out.Error, "<decrypted with cards>") {
		t.Fatalf("%+v %v", out, err)
	}
	assertAbsent(t, cf.dump(out, err), secret)

	// No answer: net/http quotes the URL, which carries the plaintext.
	cf.srv.Close()
	in = cf.input("PUT")
	in.IdempotencyKey, in.RowIndex = "k9", 9
	in.URL = cf.srv.URL + "/cards/" + template.Marker(0)
	in.Payload = nil
	in.Crypto = []template.CryptoSlot{slot(0, template.TargetPath, "card", "pathParams.card", "decrypt", "cards", ct)}
	out, err = cf.call(in)
	if err == nil || !strings.Contains(err.Error(), "/cards/<decrypted with cards>") {
		t.Fatalf("the transport error quotes the URL, scrubbed: %v", err)
	}
	assertAbsent(t, cf.dump(out, err), secret)
}

func TestCallEndpointCryptoFailuresSendNothing(t *testing.T) {
	cf := newCryptoFixture(t, func(w http.ResponseWriter, _ capturedRequest) { w.WriteHeader(200) })
	cf.store.create(t, "k")
	other := randomKey(t)
	foreign, _ := fieldcrypto.Encrypt("k", 1, other, []byte("x"))
	cases := []struct {
		name    string
		slot    template.CryptoSlot
		errType string
		needle  string
	}{
		{"missing key", slot(0, template.TargetBody, "", "a", "encrypt", "nope", "x"), ErrTypeCryptoKeyUnavailable, "not available"},
		{"not a ciphertext", slot(0, template.TargetBody, "", "a", "decrypt", "k", "plain text"), ErrTypeCryptoFailed, "not a ciphertext"},
		{"wrong key", slot(0, template.TargetBody, "", "a", "decrypt", "k", foreign), ErrTypeCryptoFailed, "does not open"},
		{"unknown version", slot(0, template.TargetBody, "", "a", "decrypt", "k", strings.Replace(foreign, ":1:", ":9:", 1)), ErrTypeCryptoFailed, "no version 9"},
		{"not a token", slot(0, template.TargetBody, "", "a", "detokenize", "k", "MRN-1"), ErrTypeCryptoFailed, "not a token"},
		{"unknown token", slot(0, template.TargetBody, "", "a", "detokenize", "k", "tok1_aaaaaaaaaaaaaaaaaaaaaaaaaa"), ErrTypeCryptoFailed, "not in the vault"},
		{"bad op", slot(0, template.TargetBody, "", "a", "hash", "k", "x"), ErrTypeCryptoFailed, "malformed"},
	}
	for i, c := range cases {
		in := cf.input("POST")
		in.RowIndex = int64(100 + i)
		in.Payload = map[string]any{"a": template.Marker(0)}
		in.Crypto = []template.CryptoSlot{c.slot}
		_, err := cf.call(in)
		if errType(err) != c.errType || !strings.Contains(err.Error(), c.needle) {
			t.Fatalf("%s: %v", c.name, err)
		}
	}
	// Revoked after use.
	cf.store.keys["k"].revoked = true
	in := cf.input("POST")
	in.Payload = map[string]any{"a": template.Marker(0)}
	in.Crypto = []template.CryptoSlot{slot(0, template.TargetBody, "", "a", "encrypt", "k", "x")}
	if _, err := cf.call(in); errType(err) != ErrTypeCryptoKeyUnavailable || !strings.Contains(err.Error(), "revoked") {
		t.Fatalf("revoked: %v", err)
	}
	// A forged marker in source data.
	cf.store.keys["k"].revoked = false
	in.Payload = map[string]any{"a": template.Marker(0), "b": template.Marker(0)}
	if _, err := cf.call(in); errType(err) != ErrTypeCryptoFailed || !strings.Contains(err.Error(), "reserved text") {
		t.Fatalf("forged marker: %v", err)
	}
	if cf.hits.Load() != 0 || len(cf.ledger.ops) != 0 {
		t.Fatalf("nothing may be sent or opened: hits=%d ops=%d", cf.hits.Load(), len(cf.ledger.ops))
	}
	// No store configured.
	cf.a.cryptoKeys = nil
	if _, err := cf.call(in); errType(err) != ErrTypeCryptoKeyUnavailable {
		t.Fatalf("no store: %v", err)
	}
}

func TestTokenizeIsStableAndDetokenizeRoundTrips(t *testing.T) {
	store := newMemCryptoStore()
	store.create(t, "vault")
	a := &Activities{cryptoKeys: store}
	resolve := func(op string, v any) any {
		t.Helper()
		in := CallEndpointInput{JobID: 1, Payload: map[string]any{"v": template.Marker(0)},
			Crypto: []template.CryptoSlot{slot(0, template.TargetBody, "", "v", op, "vault", v)}}
		send, _, err := a.applyCrypto(context.Background(), in)
		if err != nil {
			t.Fatal(err)
		}
		return send.Payload["v"]
	}
	t1 := resolve("tokenize", "MRN-0042")
	store.rotate(t, "vault")
	t2 := resolve("tokenize", "MRN-0042")
	t3 := resolve("tokenize", "MRN-0043")
	if t1 != t2 || t1 == t3 {
		t.Fatalf("tokens %v %v %v: stable per plaintext across rotation, distinct otherwise", t1, t2, t3)
	}
	if resolve("detokenize", t1) != "MRN-0042" || resolve("detokenize", t3) != "MRN-0043" {
		t.Fatal("detokenize")
	}
	if store.tokens[1][t1.(string)].Version != 1 || store.tokens[1][t3.(string)].Version != 2 {
		t.Fatal("vault rows keep the version they were sealed with")
	}
	if resolve("tokenize", nil) != nil || resolve("encrypt", nil) != nil {
		t.Fatal("null stays null")
	}
	if n := resolve("tokenize", float64(42)); !fieldcrypto.IsToken(n.(string)) || resolve("detokenize", n) != "42" {
		t.Fatal("non-text values are tokenized as their JSON text")
	}
}

func TestScrubberLeavesShortValuesInTextAlone(t *testing.T) {
	s := &cryptoScrubber{}
	s.add("42", "<decrypted with k>")
	s.add(`a"b<c>d`, "<decrypted with k>")
	if got := s.text("row 42 of 420"); got != "row 42 of 420" {
		t.Fatalf("short values are not substring-scrubbed: %s", got)
	}
	got := string(s.json([]byte(`{"id":42,"code":"42","list":["420","x a\"b<c>d y"],"s":"a<b"}`)))
	var doc map[string]any
	if err := json.Unmarshal([]byte(got), &doc); err != nil {
		t.Fatal(err)
	}
	if doc["id"] != "<decrypted with k>" || doc["code"] != "<decrypted with k>" || doc["list"].([]any)[0] != "420" ||
		doc["list"].([]any)[1] != "x <decrypted with k> y" {
		t.Fatalf("json scrub: %s", got)
	}
	if string(s.json([]byte("not json a\"b<c>d"))) != "not json <decrypted with k>" {
		t.Fatal("text bodies are scrubbed as text")
	}
	var nilScrub *cryptoScrubber
	if nilScrub.text("x") != "x" || nilScrub.err(nil) != nil {
		t.Fatal("nil scrubber is a no-op")
	}
}
