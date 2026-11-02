// Package priority decides the intake priority band of a job or package
// (BL-007) and orders the admission queue when workers are saturated.
//
// Bands are P0 (first), P1 (the default) and P2 (last). A band is derived
// once, when the work is admitted, from the first of these that applies:
//
//  1. an explicit setting on the schedule, then on the connector;
//  2. the connector's filename rules (`priority_rules`), first match wins;
//  3. the object's metadata or tags (`priority`), for object-store sources;
//  4. otherwise the default, P1.
//
// The scheduler (PickNext) starts the highest band first, first come first
// served within a band, and lets a lower band through after a bounded
// number of consecutive bypasses so P2 work is never starved.
package priority

import (
	"errors"
	"fmt"
	"path"
	"sort"
	"strconv"
	"strings"
	"time"
)

// Band is a priority band; a lower value starts first.
type Band int

const (
	P0 Band = 0
	P1 Band = 1
	P2 Band = 2
	// Default is the band of work nothing else decides.
	Default = P1
)

func (b Band) String() string { return fmt.Sprintf("P%d", int(b)) }

// Valid reports whether b is one of the three bands.
func (b Band) Valid() bool { return b >= P0 && b <= P2 }

// ParseBand reads a band from the forms configuration and APIs use: "P0",
// "p1", "2", or a JSON number. It rejects anything else.
func ParseBand(v any) (Band, error) {
	switch x := v.(type) {
	case nil:
		return 0, errors.New("priority is empty")
	case Band:
		if !x.Valid() {
			return 0, fmt.Errorf("priority %d is not P0, P1 or P2", int(x))
		}
		return x, nil
	case int:
		return ParseBand(int64(x))
	case int32:
		return ParseBand(int64(x))
	case int16:
		return ParseBand(int64(x))
	case int64:
		if x < 0 || x > 2 {
			return 0, fmt.Errorf("priority %d is not P0, P1 or P2", x)
		}
		return Band(x), nil
	case float64:
		if x != float64(int64(x)) {
			return 0, fmt.Errorf("priority %v is not P0, P1 or P2", x)
		}
		return ParseBand(int64(x))
	case string:
		s := strings.ToUpper(strings.TrimSpace(x))
		s = strings.TrimPrefix(s, "P")
		n, err := strconv.Atoi(s)
		if err != nil {
			return 0, fmt.Errorf("priority %q is not P0, P1 or P2", x)
		}
		return ParseBand(int64(n))
	default:
		return 0, fmt.Errorf("priority %v is not P0, P1 or P2", v)
	}
}

// Where a decision came from (recorded as priority_source).
const (
	SourceSchedule  = "schedule"
	SourceConnector = "connector"
	SourcePattern   = "pattern"
	SourceMetadata  = "metadata"
	SourceRequest   = "request"
	SourcePackage   = "package"
	SourceDefault   = "default"
)

// Decision is a band with its provenance, in operator-facing words.
type Decision struct {
	Band   Band   `json:"band"`
	Source string `json:"source"`
	Reason string `json:"reason"`
}

// DefaultDecision is what undecided work gets.
func DefaultDecision() Decision {
	return Decision{Band: Default, Source: SourceDefault, Reason: "default band; no schedule, connector, filename rule or object metadata set one"}
}

// Rule maps filenames matching Pattern (path.Match against the basename,
// then the full key) to a band.
type Rule struct {
	Pattern string `json:"pattern"`
	Band    Band   `json:"band"`
}

// ConnectorPolicy is what a watched connector's config_json says:
// `priority` (a band for everything it picks up) and `priority_rules`
// (`[{"pattern": "*.vip.csv", "priority": "P0"}, ...]`).
type ConnectorPolicy struct {
	Band  *Band  `json:"band,omitempty"`
	Rules []Rule `json:"rules,omitempty"`
}

// ParseConnectorPolicy reads the policy from a connector's config map. An
// invalid value is an error so a bad setting is noticed, not silently P1.
func ParseConnectorPolicy(cfg map[string]any) (ConnectorPolicy, error) {
	var p ConnectorPolicy
	if cfg == nil {
		return p, nil
	}
	if v, ok := cfg["priority"]; ok && v != nil && v != "" {
		b, err := ParseBand(v)
		if err != nil {
			return p, fmt.Errorf("connector priority: %w", err)
		}
		p.Band = &b
	}
	rules, ok := cfg["priority_rules"]
	if !ok || rules == nil {
		return p, nil
	}
	list, ok := rules.([]any)
	if !ok {
		return p, errors.New("connector priority_rules must be a list of {pattern, priority}")
	}
	for i, raw := range list {
		m, ok := raw.(map[string]any)
		if !ok {
			return p, fmt.Errorf("connector priority_rules[%d] must be {pattern, priority}", i)
		}
		pattern, _ := m["pattern"].(string)
		pattern = strings.TrimSpace(pattern)
		if pattern == "" {
			return p, fmt.Errorf("connector priority_rules[%d]: pattern is required", i)
		}
		if _, err := path.Match(pattern, ""); err != nil {
			return p, fmt.Errorf("connector priority_rules[%d]: pattern %q: %w", i, pattern, err)
		}
		b, err := ParseBand(m["priority"])
		if err != nil {
			return p, fmt.Errorf("connector priority_rules[%d]: %w", i, err)
		}
		p.Rules = append(p.Rules, Rule{Pattern: pattern, Band: b})
	}
	return p, nil
}

// Policy is everything known before looking at one object: the schedule's
// explicit band (nil when unset) and the connector's policy.
type Policy struct {
	Schedule  *Band           `json:"schedule,omitempty"`
	Connector ConnectorPolicy `json:"connector"`
}

// MatchRule returns the first rule matching the filename (basename) or the
// full key, if any.
func (p ConnectorPolicy) MatchRule(filename, key string) (Rule, bool) {
	for _, r := range p.Rules {
		if ok, _ := path.Match(r.Pattern, filename); ok {
			return r, true
		}
		if key != "" {
			if ok, _ := path.Match(r.Pattern, key); ok {
				return r, true
			}
		}
	}
	return Rule{}, false
}

// Decide applies the settings that need no object lookup (schedule,
// connector, filename rules). ok is false when none applies, in which case
// metadata or the default decides (Derive).
func Decide(p Policy, filename, key string) (Decision, bool) {
	if p.Schedule != nil {
		return Decision{Band: *p.Schedule, Source: SourceSchedule,
			Reason: fmt.Sprintf("the schedule sets %s for everything it picks up", *p.Schedule)}, true
	}
	if p.Connector.Band != nil {
		return Decision{Band: *p.Connector.Band, Source: SourceConnector,
			Reason: fmt.Sprintf("the connector sets %s for everything it picks up", *p.Connector.Band)}, true
	}
	if r, ok := p.Connector.MatchRule(filename, key); ok {
		return Decision{Band: r.Band, Source: SourcePattern,
			Reason: fmt.Sprintf("filename %s matches the connector rule %q (%s)", filename, r.Pattern, r.Band)}, true
	}
	return Decision{}, false
}

// MetadataKey is the object metadata key (S3 user metadata
// `x-amz-meta-priority`) or tag that names a band.
const MetadataKey = "priority"

// FromMetadata reads a band from an object's user metadata or tags. Keys
// are matched case-insensitively, with or without the `x-amz-meta-` prefix.
func FromMetadata(metadata, tags map[string]string) (Decision, bool) {
	find := func(m map[string]string) (string, bool) {
		for k, v := range m {
			lk := strings.ToLower(strings.TrimPrefix(strings.ToLower(k), "x-amz-meta-"))
			if lk == MetadataKey {
				return v, true
			}
		}
		return "", false
	}
	if v, ok := find(metadata); ok {
		if b, err := ParseBand(v); err == nil {
			return Decision{Band: b, Source: SourceMetadata,
				Reason: fmt.Sprintf("object metadata %s=%s", MetadataKey, strings.TrimSpace(v))}, true
		}
	}
	if v, ok := find(tags); ok {
		if b, err := ParseBand(v); err == nil {
			return Decision{Band: b, Source: SourceMetadata,
				Reason: fmt.Sprintf("object tag %s=%s", MetadataKey, strings.TrimSpace(v))}, true
		}
	}
	return Decision{}, false
}

// MetadataLoader fetches an object's user metadata and tags; nil when the
// source has none (SFTP staging, uploads).
type MetadataLoader func() (metadata map[string]string, tags map[string]string, err error)

// Derive is the whole decision for one object: the static settings, then
// the object's metadata and tags (loaded only when needed), then the
// default. A metadata lookup failure is returned so the caller can retry
// rather than silently admit at P1.
func Derive(p Policy, filename, key string, load MetadataLoader) (Decision, error) {
	if d, ok := Decide(p, filename, key); ok {
		return d, nil
	}
	if load != nil {
		meta, tags, err := load()
		if err != nil {
			return Decision{}, err
		}
		if d, ok := FromMetadata(meta, tags); ok {
			return d, nil
		}
	}
	return DefaultDecision(), nil
}

// Item is one queued unit of work the scheduler chooses between.
type Item struct {
	ID       int64
	Band     Band
	QueuedAt time.Time
}

// less is the queue order: band, then queued time, then id.
func less(a, b Item) bool {
	if a.Band != b.Band {
		return a.Band < b.Band
	}
	if !a.QueuedAt.Equal(b.QueuedAt) {
		return a.QueuedAt.Before(b.QueuedAt)
	}
	return a.ID < b.ID
}

// SortQueue orders items as the scheduler would start them without the
// fair-share exception: highest band first, oldest first within a band.
func SortQueue(items []Item) {
	sort.SliceStable(items, func(i, j int) bool { return less(items[i], items[j]) })
}

// PickNext chooses the next item to start and returns its index with the
// updated bypass counter. It is the exact admission rule:
//
//   - The head is the oldest item of the highest non-empty band.
//   - A start given to the head while a lower band also has pending work is
//     a bypass of that lower work; bypasses are counted across consecutive
//     starts. Starting the head when no lower band is pending resets the
//     count to zero.
//   - When fairShareEvery > 0 and the count has reached fairShareEvery, the
//     next start goes instead to the item that has waited longest among all
//     bands below the head's (oldest queued time, then id), and the count
//     resets to zero. fairShareEvery <= 0 disables the exception (strict
//     priority).
//
// So while lower-band work is pending, at least one of every
// fairShareEvery+1 consecutive starts goes to it, oldest first: an item
// that is the k-th oldest of the bypassed work starts within
// k*(fairShareEvery+1) starts of the head's band, however much higher-band
// work keeps arriving. Items already running are never touched.
func PickNext(items []Item, bypasses, fairShareEvery int) (pick int, newBypasses int) {
	if len(items) == 0 {
		return -1, bypasses
	}
	head := 0
	for i := range items {
		if less(items[i], items[head]) {
			head = i
		}
	}
	lower := -1
	for i := range items {
		if items[i].Band <= items[head].Band {
			continue
		}
		if lower < 0 || items[i].QueuedAt.Before(items[lower].QueuedAt) ||
			(items[i].QueuedAt.Equal(items[lower].QueuedAt) && items[i].ID < items[lower].ID) {
			lower = i
		}
	}
	if lower < 0 {
		return head, 0
	}
	if fairShareEvery > 0 && bypasses >= fairShareEvery {
		return lower, 0
	}
	return head, bypasses + 1
}

// Start is one admission Drain made.
type Start struct {
	Item
	// FairShare: the start went to lower-band work under the fair-share
	// exception rather than to the queue head.
	FairShare bool
}

// Drain starts queued work while fewer than maxRunning items run, one
// PickNext at a time. It returns the starts in order, the queue left
// waiting and the bypass counter to keep for the next decision. With
// maxRunning <= 0 nothing is capped and every item starts in queue order.
func Drain(queue []Item, running, maxRunning, bypasses, fairShareEvery int) (starts []Start, rest []Item, newBypasses int) {
	rest = append([]Item(nil), queue...)
	for len(rest) > 0 && (maxRunning <= 0 || running < maxRunning) {
		minBand := rest[0].Band
		for _, it := range rest {
			if it.Band < minBand {
				minBand = it.Band
			}
		}
		fair := fairShareEvery > 0 && bypasses >= fairShareEvery
		pick, next := PickNext(rest, bypasses, fairShareEvery)
		bypasses = next
		starts = append(starts, Start{Item: rest[pick], FairShare: fair && rest[pick].Band > minBand})
		rest = append(rest[:pick], rest[pick+1:]...)
		running++
	}
	return starts, rest, bypasses
}

// Position is the 1-based place of id in the queue order (SortQueue), or 0
// when it is not queued.
func Position(items []Item, id int64) int {
	sorted := append([]Item(nil), items...)
	SortQueue(sorted)
	for i, it := range sorted {
		if it.ID == id {
			return i + 1
		}
	}
	return 0
}
