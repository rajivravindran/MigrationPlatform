// Package template renderer: resolves per-row URL/header/payload templating
// for a Step against a Context (row fields + prior step responses).
package template

import (
	"fmt"
	"net/url"
	"regexp"
	"sort"
	"strings"
)

// Rendered is the per-row, resolved destination ready to be turned into an
// http.Request. URL is fully composed (path-substituted + query-encoded).
type Rendered struct {
	URL     string
	Headers map[string]string
}

var placeholderRe = regexp.MustCompile(`\{([A-Za-z_][A-Za-z0-9_]*)\}`)

// RenderDestination resolves PathParams, QueryParams and Headers against the
// render context. It returns an error for any unresolved {placeholder} in the
// URL after substitution, for any path param whose value cannot be resolved,
// and for any $fromResponse expression whose JSONPath matches nothing.
func RenderDestination(d Destination, ctx *Context) (Rendered, error) {
	rendered := Rendered{Headers: map[string]string{}}

	rawURL := d.URL
	if len(d.PathParams) > 0 {
		// Iterate sorted for determinism in tests / idempotency keys.
		keys := make([]string, 0, len(d.PathParams))
		for k := range d.PathParams {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			v, ok, err := resolveValueAt(d.PathParams[k], ctx, TargetPath, k)
			if err != nil {
				return rendered, fmt.Errorf("pathParam %q: %w", k, err)
			}
			if !ok {
				return rendered, fmt.Errorf("pathParam %q has no value in row", k)
			}
			rawURL = strings.ReplaceAll(rawURL, "{"+k+"}", url.PathEscape(v))
		}
	}
	if leftover := placeholderRe.FindAllStringSubmatch(rawURL, -1); len(leftover) > 0 {
		names := make([]string, 0, len(leftover))
		for _, m := range leftover {
			names = append(names, m[1])
		}
		return rendered, fmt.Errorf("unresolved url placeholder(s): %s", strings.Join(names, ","))
	}

	if len(d.QueryParams) > 0 {
		u, err := url.Parse(rawURL)
		if err != nil {
			return rendered, fmt.Errorf("parse url for query append: %w", err)
		}
		q := u.Query()
		// Sort outer keys for determinism. For repeated values we preserve the
		// caller's slice ordering.
		keys := make([]string, 0, len(d.QueryParams))
		for k := range d.QueryParams {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			switch arr := d.QueryParams[k].(type) {
			case []any:
				for _, item := range arr {
					v, ok, err := resolveValueAt(item, ctx, TargetQuery, k)
					if err != nil {
						return rendered, fmt.Errorf("queryParam %q: %w", k, err)
					}
					if ok {
						q.Add(k, v)
					}
				}
			default:
				v, ok, err := resolveValueAt(arr, ctx, TargetQuery, k)
				if err != nil {
					return rendered, fmt.Errorf("queryParam %q: %w", k, err)
				}
				if ok {
					q.Set(k, v)
				}
			}
		}
		u.RawQuery = q.Encode()
		rawURL = u.String()
	}
	rendered.URL = rawURL

	// Sorted so $crypto slots are numbered the same way on every replay.
	headerKeys := make([]string, 0, len(d.Headers))
	for k := range d.Headers {
		headerKeys = append(headerKeys, k)
	}
	sort.Strings(headerKeys)
	for _, k := range headerKeys {
		expr := d.Headers[k]
		v, ok, err := resolveValueAt(expr, ctx, TargetHeader, k)
		if err != nil {
			return rendered, fmt.Errorf("header %q: %w", k, err)
		}
		if ok {
			rendered.Headers[k] = v
		}
	}

	return rendered, nil
}

// RenderLookup resolves a delivery lookup request like a destination.
func RenderLookup(l Lookup, ctx *Context) (Rendered, error) {
	return renderWithoutCrypto(Destination{
		URL: l.URL, PathParams: l.PathParams, QueryParams: l.QueryParams, Headers: l.Headers,
	}, ctx, "delivery.lookup")
}

// renderWithoutCrypto renders a request that is sent without the crypto
// tier (a delivery lookup, a reconciliation read-back): a $crypto value in
// it is an error.
func renderWithoutCrypto(d Destination, ctx *Context, what string) (Rendered, error) {
	before := len(ctx.crypto)
	r, err := RenderDestination(d, ctx)
	if len(ctx.crypto) > before {
		ctx.crypto = ctx.crypto[:before]
		return Rendered{}, fmt.Errorf("$crypto is not supported in %s", what)
	}
	return r, err
}

// RenderPayload materializes a payload mapping template against the render
// context. $from pulls row fields, $fromResponse pulls JSONPath matches from
// prior step responses (hard error on no match), $py sigils are passed
// through untouched (they are evaluated by the Python transform tier).
func RenderPayload(tpl map[string]any, ctx *Context) (map[string]any, error) {
	if tpl == nil {
		return map[string]any{}, nil
	}
	out := make(map[string]any, len(tpl))
	// Sorted so $crypto slots are numbered the same way on every replay.
	keys := make([]string, 0, len(tpl))
	for k := range tpl {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	for _, k := range keys {
		rv, err := renderValue(tpl[k], ctx, []any{k})
		if err != nil {
			return nil, fmt.Errorf("payload key %q: %w", k, err)
		}
		out[k] = rv
	}
	return out, nil
}

// renderValue renders one payload value; at is its location in the
// payload (map keys and list indexes), used by $crypto slots.
func renderValue(tpl any, ctx *Context, at []any) (any, error) {
	switch v := tpl.(type) {
	case map[string]any:
		if spec, ok := v[CryptoKey].(map[string]any); ok {
			return renderCryptoBody(spec, ctx, at)
		}
		if steps, ok := v[StepsKey]; ok && pipelineHasCrypto(steps) {
			if !ctx.FieldSteps {
				// Rendering the plain input would send the value unprotected.
				return nil, fmt.Errorf("a field pipeline with a $crypto step cannot run on this path")
			}
			return renderCryptoPipeline(v, steps.([]any), ctx, at)
		}
		if steps, ok := v[StepsKey]; ok && ctx.FieldSteps {
			return renderPipeline(v, steps, ctx)
		}
		if from, ok := v["$from"].(string); ok {
			if x, ok := ctx.Row[from]; ok {
				return x, nil
			}
			return nil, nil
		}
		if step, ok := v["$fromResponse"].(string); ok {
			path, _ := v["path"].(string)
			return ctx.ResolveResponsePath(step, path)
		}
		if body, ok := v[LookupKey]; ok {
			return ctx.resolveLookup(body)
		}
		if lit, ok := v["$literal"]; ok {
			return lit, nil
		}
		if _, ok := v["$py"].(string); ok {
			// Python evaluation happens inside the transform-worker activity.
			// The pure-Go path passes the sigil through unchanged.
			return v, nil
		}
		out := make(map[string]any, len(v))
		keys := make([]string, 0, len(v))
		for k := range v {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			rv, err := renderValue(v[k], ctx, extend(at, k))
			if err != nil {
				return nil, err
			}
			out[k] = rv
		}
		return out, nil
	case []any:
		out := make([]any, len(v))
		for i, vv := range v {
			rv, err := renderValue(vv, ctx, extend(at, i))
			if err != nil {
				return nil, err
			}
			out[i] = rv
		}
		return out, nil
	default:
		return v, nil
	}
}

// StepsKey marks a per-field pipeline; ValueKey carries its resolved input.
const (
	StepsKey = "$steps"
	ValueKey = "$value"
)

// renderPipeline resolves a pipeline's input — one field, a list of fields
// (giving a list), or a prior step's response — and returns
// {"$value": input, "$steps": steps} for the Python tier to apply.
func renderPipeline(node map[string]any, steps any, ctx *Context) (any, error) {
	var input any
	switch from := node["$from"].(type) {
	case string:
		input = ctx.Row[from]
	case []any:
		values := make([]any, len(from))
		for i, f := range from {
			if name, ok := f.(string); ok {
				values[i] = ctx.Row[name]
			}
		}
		input = values
	default:
		if step, ok := node["$fromResponse"].(string); ok {
			path, _ := node["path"].(string)
			v, err := ctx.ResolveResponsePath(step, path)
			if err != nil {
				return nil, err
			}
			input = v
		} else if body, ok := node[LookupKey]; ok {
			v, err := ctx.resolveLookup(body)
			if err != nil {
				return nil, err
			}
			input = v
		}
	}
	return map[string]any{ValueKey: input, StepsKey: steps}, nil
}

// HasFieldSteps reports whether a mapping uses per-field pipelines.
// $literal values are data and are not searched.
func HasFieldSteps(v any) bool {
	switch x := v.(type) {
	case map[string]any:
		if _, ok := x[StepsKey]; ok {
			return true
		}
		if _, ok := x["$literal"]; ok {
			return false
		}
		for _, vv := range x {
			if HasFieldSteps(vv) {
				return true
			}
		}
	case []any:
		for _, vv := range x {
			if HasFieldSteps(vv) {
				return true
			}
		}
	}
	return false
}

// resolveValueExpr maps a schema "ValueExpr" (string | {$from} | {$literal} |
// {$fromResponse,path} | {$lookup}) to a concrete string.
// Returns (value, true, nil) on success, ("", false, nil) when a $from
// reference resolves to a missing/nil row value, and a non-nil error for
// $fromResponse expressions that cannot be resolved (hard failure).
// A {$crypto} value is an error here; see resolveValueAt.
func resolveValueExpr(expr any, ctx *Context) (string, bool, error) {
	return resolveValueAt(expr, ctx, "", "")
}

// resolveValueAt is resolveValueExpr for a destination value: target and
// name say where it goes, so a {$crypto} value renders as a slot marker
// that CallEndpoint replaces with the result.
func resolveValueAt(expr any, ctx *Context, target, name string) (string, bool, error) {
	switch v := expr.(type) {
	case string:
		return v, true, nil
	case map[string]any:
		if spec, ok := v[CryptoKey].(map[string]any); ok {
			return renderCryptoParam(spec, ctx, target, name)
		}
		if from, ok := v["$from"].(string); ok {
			rv, present := ctx.Row[from]
			if !present || rv == nil {
				return "", false, nil
			}
			return coerceToString(rv), true, nil
		}
		if lit, ok := v["$literal"].(string); ok {
			return lit, true, nil
		}
		if step, ok := v["$fromResponse"].(string); ok {
			path, _ := v["path"].(string)
			rv, err := ctx.ResolveResponsePath(step, path)
			if err != nil {
				return "", false, err
			}
			if rv == nil {
				return "", false, fmt.Errorf("JSONPath %q resolved to null in response of step %q", path, step)
			}
			return coerceToString(rv), true, nil
		}
		if body, ok := v[LookupKey]; ok {
			rv, err := ctx.resolveLookup(body)
			if err != nil {
				return "", false, err
			}
			if rv == nil {
				return "", false, nil
			}
			return coerceToString(rv), true, nil
		}
	}
	return "", false, nil
}

func coerceToString(v any) string {
	switch x := v.(type) {
	case string:
		return x
	case fmt.Stringer:
		return x.String()
	default:
		return fmt.Sprint(v)
	}
}
