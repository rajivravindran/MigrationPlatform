package main

import (
	"crypto/rand"
	"encoding/hex"
	"net/http"
	"net/url"
	"strings"
	"time"
)

// OAuth2 client-credentials token endpoint (DEF-013). When
// Config.OAuthClientID is set, POST /oauth/token issues bearer tokens and
// the destination routes accept only a token it issued that has not
// expired. Tokens expire after OAuthExpiresIn seconds or, when
// OAuthTokenMaxUses > 0, after that many accepted requests: a
// deterministic "expiry mid-job" the worker must survive by refreshing.

// TokenRequest records one call to the token endpoint.
type TokenRequest struct {
	Seq        int64     `json:"seq"`
	At         time.Time `json:"at"`
	ClientID   string    `json:"client_id"`
	ClientAuth string    `json:"client_auth"` // basic | post | none
	Scope      string    `json:"scope,omitempty"`
	Audience   string    `json:"audience,omitempty"`
	Outcome    string    `json:"outcome"` // issued | invalid_client | unsupported_grant_type
	Status     int       `json:"status"`
}

type issuedToken struct {
	expires time.Time
	uses    int
	revoked bool
}

func (s *Server) oauthEnabled() bool { return s.cfg.OAuthClientID != "" }

func newToken() string {
	b := make([]byte, 16)
	_, _ = rand.Read(b)
	return "fx-" + hex.EncodeToString(b)
}

func (s *Server) handleToken(w http.ResponseWriter, r *http.Request) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.oauthEnabled() {
		writeJSON(w, http.StatusNotFound, map[string]any{"error": "oauth not configured"})
		return
	}
	_ = r.ParseForm()
	req := TokenRequest{At: time.Now().UTC(), Scope: r.PostForm.Get("scope"), Audience: r.PostForm.Get("audience")}
	s.tokenSeq++
	req.Seq = s.tokenSeq
	id, secret, basic := r.BasicAuth()
	switch {
	case basic:
		// RFC 6749 §2.3.1: both parts are form-encoded before base64.
		id, _ = url.QueryUnescape(id)
		secret, _ = url.QueryUnescape(secret)
		req.ClientAuth = "basic"
	case r.PostForm.Get("client_id") != "":
		id, secret = r.PostForm.Get("client_id"), r.PostForm.Get("client_secret")
		req.ClientAuth = "post"
	default:
		req.ClientAuth = "none"
	}
	req.ClientID = id
	reply := func(status int, outcome string, body map[string]any) {
		req.Status, req.Outcome = status, outcome
		s.tokenRequests = append(s.tokenRequests, req)
		w.Header().Set("Cache-Control", "no-store")
		writeJSON(w, status, body)
	}
	if r.PostForm.Get("grant_type") != "client_credentials" {
		reply(http.StatusBadRequest, "unsupported_grant_type", map[string]any{"error": "unsupported_grant_type"})
		return
	}
	if id != s.cfg.OAuthClientID || secret != s.cfg.OAuthClientSecret {
		reply(http.StatusUnauthorized, "invalid_client", map[string]any{"error": "invalid_client", "error_description": "client authentication failed"})
		return
	}
	expiresIn := s.cfg.OAuthExpiresIn
	if expiresIn <= 0 {
		expiresIn = 3600
	}
	tok := newToken()
	s.tokens[tok] = &issuedToken{expires: time.Now().Add(time.Duration(expiresIn) * time.Second)}
	s.issued = append(s.issued, tok)
	body := map[string]any{"access_token": tok, "token_type": "Bearer", "expires_in": expiresIn}
	if req.Scope != "" {
		body["scope"] = req.Scope
	}
	reply(http.StatusOK, "issued", body)
}

// bearerValid checks and counts one use of an issued token. Caller holds mu.
func (s *Server) bearerValid(r *http.Request) bool {
	tok := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
	t, ok := s.tokens[tok]
	if !ok || t.revoked || time.Now().After(t.expires) {
		return false
	}
	if s.cfg.OAuthTokenMaxUses > 0 && t.uses >= s.cfg.OAuthTokenMaxUses {
		return false
	}
	t.uses++
	return true
}

// handleOAuthState returns token-endpoint activity and, because this is a
// test-only fixture, the issued tokens so the harness can prove none of
// them leaked into the platform's history, rows or logs.
func (s *Server) handleOAuthState(w http.ResponseWriter, _ *http.Request) {
	s.mu.Lock()
	defer s.mu.Unlock()
	active := 0
	for _, t := range s.tokens {
		if !t.revoked && time.Now().Before(t.expires) {
			active++
		}
	}
	reqs := append([]TokenRequest{}, s.tokenRequests...)
	writeJSON(w, http.StatusOK, map[string]any{
		"token_requests": reqs, "issued_tokens": append([]string{}, s.issued...), "active_tokens": active,
	})
}

// handleOAuthRevoke revokes every issued token now (an early revocation or
// a server-side expiry the client cannot see).
func (s *Server) handleOAuthRevoke(w http.ResponseWriter, _ *http.Request) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for _, t := range s.tokens {
		t.revoked = true
	}
	writeJSON(w, http.StatusOK, map[string]any{"ok": true, "revoked": len(s.tokens)})
}
