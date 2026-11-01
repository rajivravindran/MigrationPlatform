// Package oauth2cc implements the OAuth2 client-credentials grant
// (RFC 6749 §4.4) for destination calls: a token request against the
// destination's token URL and a token cache shared by every goroutine of
// the worker.
//
// Neither the client secret nor an access token ever appears in an error
// message produced here; callers must not log them either.
package oauth2cc

import (
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Client authentication methods at the token endpoint (RFC 6749 §2.3.1).
const (
	ClientAuthBasic = "basic" // client_secret_basic (default)
	ClientAuthPost  = "post"  // client_secret_post
)

const (
	// refreshMargin is how long before expires_in a cached token is
	// replaced, so a token never expires in flight.
	refreshMargin = 60 * time.Second
	// unknownLifetime applies when the token response has no expires_in;
	// a 401 from the destination still forces a refresh.
	unknownLifetime = 5 * time.Minute
	maxEntries      = 1024
	maxTokenBody    = 64 << 10
)

// Config is one destination's client-credentials setup. ClientSecret is the
// decrypted value of the destination secret the template names.
type Config struct {
	TokenURL     string
	ClientID     string
	ClientSecret string
	Scope        string
	Audience     string
	// ClientAuth is ClientAuthBasic (default) or ClientAuthPost.
	ClientAuth string
}

func (c Config) clientAuth() string {
	if c.ClientAuth == "" {
		return ClientAuthBasic
	}
	return c.ClientAuth
}

// key identifies a cached token: per organization, token URL, client,
// scope and audience. The client secret is held as a digest so a rotated
// secret fetches a new token on the next call.
type key struct {
	org                                       int64
	tokenURL, clientID, scope, audience, auth string
	secret                                    [32]byte
}

func keyFor(org int64, c Config) key {
	return key{
		org: org, tokenURL: c.TokenURL, clientID: c.ClientID, scope: c.Scope, audience: c.Audience,
		auth: c.clientAuth(), secret: sha256.Sum256([]byte(c.ClientSecret)),
	}
}

// Token is an access token and what the token endpoint said about it.
type Token struct {
	AccessToken string
	TokenType   string
	// ExpiresIn is the lifetime the server reported, in seconds (0 = none).
	ExpiresIn int
	Scope     string
	// Status is the token endpoint's HTTP status.
	Status    int
	refreshAt time.Time
}

// Error is a failed token request. Its message is safe to show and store:
// it carries the HTTP status and the OAuth2 error code, never a credential.
type Error struct {
	// Status is the token endpoint's HTTP status; 0 when no response came.
	Status int
	// Code is the OAuth2 "error" field (e.g. invalid_client), if any.
	Code string
	// Retryable is true for transport failures, 408, 429 and 5xx.
	Retryable bool
	msg       string
}

func (e *Error) Error() string { return e.msg }

// Client fetches and caches tokens. The zero value is not usable; set HTTP.
type Client struct {
	// HTTP sends token requests. Use the egress-guarded client so token
	// URLs obey the same private-address rules as destination calls.
	HTTP *http.Client
	// AllowHTTP permits http:// token URLs (ALLOW_PRIVATE_DESTINATIONS,
	// development only). Otherwise only https is accepted.
	AllowHTTP bool
	// Now is the clock (tests); nil uses time.Now.
	Now func() time.Time
	// OnRequest, if set, observes every token request: the HTTP status, or
	// 0 with the transport error.
	OnRequest func(status int, err error)

	mu      sync.Mutex
	entries map[key]*entry
}

// entry serializes refreshes of one key: concurrent callers wait for one
// request instead of each fetching a token.
type entry struct {
	lock chan struct{}
	tok  *Token
}

func (c *Client) now() time.Time {
	if c.Now != nil {
		return c.Now()
	}
	return time.Now()
}

func (c *Client) entry(k key) *entry {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.entries == nil || len(c.entries) >= maxEntries {
		c.entries = map[key]*entry{}
	}
	e, ok := c.entries[k]
	if !ok {
		e = &entry{lock: make(chan struct{}, 1)}
		c.entries[k] = e
	}
	return e
}

func (e *entry) acquire(ctx context.Context) error {
	select {
	case e.lock <- struct{}{}:
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

func (e *entry) release() { <-e.lock }

// Token returns a cached token for (org, cfg) or fetches a new one when
// there is none or it is within a minute of expiry.
func (c *Client) Token(ctx context.Context, org int64, cfg Config) (Token, error) {
	e := c.entry(keyFor(org, cfg))
	if err := e.acquire(ctx); err != nil {
		return Token{}, err
	}
	defer e.release()
	if e.tok != nil && c.now().Before(e.tok.refreshAt) {
		return *e.tok, nil
	}
	tok, err := c.Fetch(ctx, cfg)
	if err != nil {
		e.tok = nil
		return Token{}, err
	}
	e.tok = &tok
	return tok, nil
}

// Invalidate drops the cached token for (org, cfg) if it is still
// accessToken: after a 401 only the first caller forces a refresh, and the
// others pick up the token it fetched.
func (c *Client) Invalidate(ctx context.Context, org int64, cfg Config, accessToken string) {
	e := c.entry(keyFor(org, cfg))
	if err := e.acquire(ctx); err != nil {
		return
	}
	defer e.release()
	if e.tok != nil && e.tok.AccessToken == accessToken {
		e.tok = nil
	}
}

// CheckTokenURL validates a token URL's shape: https (http only when
// allowHTTP), a host, and no embedded credentials.
func CheckTokenURL(raw string, allowHTTP bool) error {
	u, err := url.Parse(raw)
	if err != nil || u.Host == "" {
		return errors.New("tokenUrl must be an absolute http(s) URL")
	}
	switch u.Scheme {
	case "https":
	case "http":
		if !allowHTTP {
			return errors.New("tokenUrl must use https")
		}
	default:
		return errors.New("tokenUrl must be an absolute http(s) URL")
	}
	if u.User != nil {
		return errors.New("tokenUrl must not embed credentials")
	}
	return nil
}

// Fetch performs one token request without the cache (Test connection).
func (c *Client) Fetch(ctx context.Context, cfg Config) (Token, error) {
	fail := func(status int, code string, retryable bool, format string, args ...any) error {
		msg := "OAuth2 token request failed: " + fmt.Sprintf(format, args...)
		return &Error{Status: status, Code: code, Retryable: retryable, msg: redact(msg, cfg.ClientSecret)}
	}
	if cfg.ClientID == "" {
		return Token{}, fail(0, "", false, "clientId is required")
	}
	if err := CheckTokenURL(cfg.TokenURL, c.AllowHTTP); err != nil {
		return Token{}, fail(0, "", false, "%s", err.Error())
	}
	auth := cfg.clientAuth()
	if auth != ClientAuthBasic && auth != ClientAuthPost {
		return Token{}, fail(0, "", false, "clientAuth %q is not supported (use basic or post)", auth)
	}

	form := url.Values{"grant_type": {"client_credentials"}}
	if cfg.Scope != "" {
		form.Set("scope", cfg.Scope)
	}
	if cfg.Audience != "" {
		form.Set("audience", cfg.Audience)
	}
	if auth == ClientAuthPost {
		form.Set("client_id", cfg.ClientID)
		form.Set("client_secret", cfg.ClientSecret)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, cfg.TokenURL, strings.NewReader(form.Encode()))
	if err != nil {
		return Token{}, fail(0, "", false, "invalid tokenUrl")
	}
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	req.Header.Set("Accept", "application/json")
	if auth == ClientAuthBasic {
		// RFC 6749 §2.3.1: both parts form-encoded before base64.
		pair := url.QueryEscape(cfg.ClientID) + ":" + url.QueryEscape(cfg.ClientSecret)
		req.Header.Set("Authorization", "Basic "+base64.StdEncoding.EncodeToString([]byte(pair)))
	}

	started := c.now()
	resp, err := c.HTTP.Do(req)
	if err != nil {
		if c.OnRequest != nil {
			c.OnRequest(0, err)
		}
		return Token{}, fail(0, "", true, "%s", transportMessage(err))
	}
	defer resp.Body.Close()
	if c.OnRequest != nil {
		c.OnRequest(resp.StatusCode, nil)
	}
	raw, _ := io.ReadAll(io.LimitReader(resp.Body, maxTokenBody))

	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		var body struct {
			Error       string `json:"error"`
			Description string `json:"error_description"`
		}
		_ = json.Unmarshal(raw, &body)
		code := sanitizeCode(body.Error)
		retryable := resp.StatusCode == http.StatusRequestTimeout || resp.StatusCode == http.StatusTooManyRequests ||
			resp.StatusCode >= 500
		detail := code
		if detail == "" {
			detail = strings.ToLower(http.StatusText(resp.StatusCode))
		}
		if d := sanitizeDescription(body.Description); d != "" {
			detail += " (" + d + ")"
		}
		return Token{}, fail(resp.StatusCode, code, retryable, "%d %s", resp.StatusCode, detail)
	}

	var body struct {
		AccessToken string          `json:"access_token"`
		TokenType   string          `json:"token_type"`
		ExpiresIn   json.RawMessage `json:"expires_in"`
		Scope       string          `json:"scope"`
	}
	if err := json.Unmarshal(raw, &body); err != nil {
		return Token{}, fail(resp.StatusCode, "", false, "%d response is not JSON", resp.StatusCode)
	}
	if body.AccessToken == "" {
		return Token{}, fail(resp.StatusCode, "", false, "%d response has no access_token", resp.StatusCode)
	}
	expiresIn := parseExpiresIn(body.ExpiresIn)
	tok := Token{
		AccessToken: body.AccessToken, TokenType: body.TokenType, ExpiresIn: expiresIn, Scope: body.Scope,
		Status: resp.StatusCode, refreshAt: started.Add(lifetime(expiresIn)),
	}
	return tok, nil
}

// lifetime is how long a token is reused: expires_in minus a minute, half
// of a very short lifetime, or a default when the server gave none.
func lifetime(expiresIn int) time.Duration {
	d := time.Duration(expiresIn) * time.Second
	switch {
	case expiresIn <= 0:
		return unknownLifetime
	case d > 2*refreshMargin:
		return d - refreshMargin
	default:
		return d / 2
	}
}

// parseExpiresIn accepts a number or a numeric string (some servers quote it).
func parseExpiresIn(raw json.RawMessage) int {
	s := strings.Trim(strings.TrimSpace(string(raw)), `"`)
	if s == "" || s == "null" {
		return 0
	}
	f, err := strconv.ParseFloat(s, 64)
	if err != nil || f <= 0 {
		return 0
	}
	return int(f)
}

// sanitizeCode keeps an OAuth2 error code to its RFC 6749 charset.
func sanitizeCode(s string) string {
	var b strings.Builder
	for _, r := range s {
		if r >= 0x20 && r <= 0x7e && r != '"' && r != '\\' {
			b.WriteRune(r)
		}
		if b.Len() >= 64 {
			break
		}
	}
	return b.String()
}

func sanitizeDescription(s string) string {
	s = strings.Join(strings.Fields(s), " ")
	if len(s) > 200 {
		s = s[:200] + "…"
	}
	return s
}

// transportMessage describes a failed request without the URL's query.
func transportMessage(err error) string {
	var uerr *url.Error
	if errors.As(err, &uerr) {
		err = uerr.Err
	}
	if errors.Is(err, context.DeadlineExceeded) {
		return "token endpoint timed out"
	}
	return err.Error()
}

// redact removes the client secret from a message (defence in depth: no
// message built here includes it).
func redact(msg, secret string) string {
	if len(secret) >= 4 {
		msg = strings.ReplaceAll(msg, secret, "[redacted]")
	}
	return msg
}
