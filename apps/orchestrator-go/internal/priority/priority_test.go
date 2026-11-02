package priority

import (
	"errors"
	"math/rand"
	"testing"
	"time"
)

func band(b Band) *Band { return &b }

func TestParseBand(t *testing.T) {
	for _, tc := range []struct {
		in   any
		want Band
	}{
		{"P0", P0}, {"p2", P2}, {" P1 ", P1}, {"1", P1}, {0, P0}, {int64(2), P2}, {float64(1), P1}, {P2, P2},
	} {
		got, err := ParseBand(tc.in)
		if err != nil || got != tc.want {
			t.Errorf("ParseBand(%v) = %v, %v; want %v", tc.in, got, err, tc.want)
		}
	}
	for _, bad := range []any{"P3", "high", "", nil, 3, -1, 1.5, true} {
		if _, err := ParseBand(bad); err == nil {
			t.Errorf("ParseBand(%v) accepted", bad)
		}
	}
}

func TestParseConnectorPolicy(t *testing.T) {
	p, err := ParseConnectorPolicy(map[string]any{
		"priority": "P2",
		"priority_rules": []any{
			map[string]any{"pattern": "*.vip.csv", "priority": "P0"},
			map[string]any{"pattern": "incoming/bulk/*", "priority": float64(2)},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	if p.Band == nil || *p.Band != P2 || len(p.Rules) != 2 || p.Rules[0].Band != P0 || p.Rules[1].Pattern != "incoming/bulk/*" {
		t.Fatalf("policy %+v", p)
	}
	if p, err := ParseConnectorPolicy(nil); err != nil || p.Band != nil || p.Rules != nil {
		t.Fatalf("nil config: %+v %v", p, err)
	}
	for name, cfg := range map[string]map[string]any{
		"bad band":        {"priority": "urgent"},
		"rules not list":  {"priority_rules": "x"},
		"rule no pattern": {"priority_rules": []any{map[string]any{"priority": "P0"}}},
		"rule bad band":   {"priority_rules": []any{map[string]any{"pattern": "*", "priority": "P9"}}},
		"rule bad glob":   {"priority_rules": []any{map[string]any{"pattern": "[", "priority": "P0"}}},
	} {
		if _, err := ParseConnectorPolicy(cfg); err == nil {
			t.Errorf("%s accepted", name)
		}
	}
}

func TestDeriveOrderOfSources(t *testing.T) {
	rules := ConnectorPolicy{Rules: []Rule{{Pattern: "*.vip.csv", Band: P0}, {Pattern: "orgs/1/bulk/*", Band: P2}}}
	meta := func() (map[string]string, map[string]string, error) {
		return map[string]string{"X-Amz-Meta-Priority": "P0"}, nil, nil
	}
	noMeta := func() (map[string]string, map[string]string, error) {
		t.Fatal("metadata consulted although a setting decided")
		return nil, nil, nil
	}

	// 1. schedule beats everything else.
	d, err := Derive(Policy{Schedule: band(P2), Connector: ConnectorPolicy{Band: band(P0), Rules: rules.Rules}}, "a.vip.csv", "orgs/1/in/a.vip.csv", noMeta)
	if err != nil || d.Band != P2 || d.Source != SourceSchedule {
		t.Fatalf("schedule: %+v %v", d, err)
	}
	// 2. connector setting beats rules and metadata.
	d, _ = Derive(Policy{Connector: ConnectorPolicy{Band: band(P2), Rules: rules.Rules}}, "a.vip.csv", "orgs/1/in/a.vip.csv", noMeta)
	if d.Band != P2 || d.Source != SourceConnector {
		t.Fatalf("connector: %+v", d)
	}
	// 3. filename rule on the basename, first match wins.
	d, _ = Derive(Policy{Connector: rules}, "a.vip.csv", "orgs/1/in/a.vip.csv", noMeta)
	if d.Band != P0 || d.Source != SourcePattern {
		t.Fatalf("pattern: %+v", d)
	}
	// 3b. a rule may match the full key.
	d, _ = Derive(Policy{Connector: rules}, "x.csv", "orgs/1/bulk/x.csv", noMeta)
	if d.Band != P2 || d.Source != SourcePattern {
		t.Fatalf("key pattern: %+v", d)
	}
	// 4. metadata when nothing matches.
	d, err = Derive(Policy{Connector: rules}, "plain.csv", "orgs/1/in/plain.csv", meta)
	if err != nil || d.Band != P0 || d.Source != SourceMetadata {
		t.Fatalf("metadata: %+v %v", d, err)
	}
	// 4b. tags are read after metadata; an unparsable value is ignored.
	d, _ = Derive(Policy{}, "plain.csv", "", func() (map[string]string, map[string]string, error) {
		return map[string]string{"priority": "soon"}, map[string]string{"Priority": "p2"}, nil
	})
	if d.Band != P2 || d.Source != SourceMetadata {
		t.Fatalf("tag: %+v", d)
	}
	// 5. the default.
	d, _ = Derive(Policy{}, "plain.csv", "", nil)
	if d.Band != P1 || d.Source != SourceDefault {
		t.Fatalf("default: %+v", d)
	}
	d, _ = Derive(Policy{}, "plain.csv", "", func() (map[string]string, map[string]string, error) { return nil, nil, nil })
	if d.Band != P1 || d.Source != SourceDefault {
		t.Fatalf("default after empty metadata: %+v", d)
	}
	// A metadata lookup failure is an error, not a silent P1.
	if _, err := Derive(Policy{}, "plain.csv", "", func() (map[string]string, map[string]string, error) {
		return nil, nil, errors.New("stat failed")
	}); err == nil {
		t.Fatal("metadata failure ignored")
	}
}

func q(id int64, b Band, sec int) Item {
	return Item{ID: id, Band: b, QueuedAt: time.Date(2026, 11, 2, 0, 0, sec, 0, time.UTC)}
}

func TestPickNextBandThenFIFO(t *testing.T) {
	items := []Item{q(1, P2, 0), q(2, P1, 5), q(3, P0, 9), q(4, P1, 3), q(5, P0, 12)}
	pick, by := PickNext(items, 0, 4)
	if items[pick].ID != 3 || by != 1 {
		t.Fatalf("pick %d bypasses %d; want the oldest P0 (3) and one bypass", items[pick].ID, by)
	}
	SortQueue(items)
	var order []int64
	for _, it := range items {
		order = append(order, it.ID)
	}
	want := []int64{3, 5, 4, 2, 1}
	for i := range want {
		if order[i] != want[i] {
			t.Fatalf("queue order %v, want %v", order, want)
		}
	}
	if Position(items, 1) != 5 || Position(items, 99) != 0 {
		t.Fatalf("positions %d %d", Position(items, 1), Position(items, 99))
	}
	// Same queued time: lower id first.
	same := []Item{q(9, P1, 0), q(7, P1, 0)}
	if pick, _ := PickNext(same, 0, 4); same[pick].ID != 7 {
		t.Fatal("tie not broken by id")
	}
}

func TestPickNextFairShareLetsLowerBandThrough(t *testing.T) {
	// P0 keeps arriving; with fairShareEvery = 2 the third start goes to
	// the oldest lower-band item, and the counter resets.
	items := []Item{q(1, P2, 0), q(2, P1, 1), q(3, P0, 2), q(4, P0, 3), q(5, P0, 4)}
	var starts []int64
	by := 0
	for len(items) > 0 {
		var pick int
		pick, by = PickNext(items, by, 2)
		starts = append(starts, items[pick].ID)
		items = append(items[:pick], items[pick+1:]...)
	}
	// Two P0 starts, then the longest-waiting lower item (P2 #1, queued
	// before P1 #2), then the last P0, then P1.
	want := []int64{3, 4, 1, 5, 2}
	for i := range want {
		if starts[i] != want[i] {
			t.Fatalf("starts %v, want %v", starts, want)
		}
	}
	// No lower band pending: the counter resets instead of growing.
	only := []Item{q(1, P0, 0), q(2, P0, 1)}
	if _, by := PickNext(only, 7, 2); by != 0 {
		t.Fatalf("bypasses %d, want 0 when nothing is bypassed", by)
	}
	// fairShareEvery <= 0 is strict priority.
	strict := []Item{q(1, P2, 0), q(2, P0, 1)}
	if pick, _ := PickNext(strict, 100, 0); strict[pick].ID != 2 {
		t.Fatal("strict priority picked the lower band")
	}
	if pick, _ := PickNext(nil, 0, 2); pick != -1 {
		t.Fatal("empty queue")
	}
}

// Starvation property: with a never-ending stream of P0 arrivals, a P2
// item that is the k-th oldest bypassed item starts within
// k*(fairShareEvery+1) starts.
func TestPickNextNeverStarvesLowerBands(t *testing.T) {
	rng := rand.New(rand.NewSource(7))
	for trial := 0; trial < 200; trial++ {
		every := 1 + rng.Intn(6)
		var items []Item
		next := int64(1)
		t0 := time.Date(2026, 11, 2, 0, 0, 0, 0, time.UTC)
		add := func(b Band, sec int) int64 {
			id := next
			next++
			items = append(items, Item{ID: id, Band: b, QueuedAt: t0.Add(time.Duration(sec) * time.Second)})
			return id
		}
		// Some lower-band work waits first, then a P1 item, then the target
		// P2 behind k-1 older lower-band items.
		k := 1 + rng.Intn(5)
		for i := 0; i < k-1; i++ {
			if rng.Intn(2) == 0 {
				add(P1, i)
			} else {
				add(P2, i)
			}
		}
		target := add(P2, k)
		for i := 0; i < 3; i++ {
			add(P0, 100+i)
		}
		by := rng.Intn(every + 1)
		bound := k * (every + 1)
		started := 0
		for started <= bound {
			pick, nb := PickNext(items, by, every)
			by = nb
			id := items[pick].ID
			items = append(items[:pick], items[pick+1:]...)
			started++
			if id == target {
				break
			}
			// P0 work keeps arriving faster than it is started.
			add(P0, 200+started)
			add(P0, 300+started)
		}
		if started > bound {
			t.Fatalf("trial %d: P2 item not started within %d starts (every=%d, k=%d)", trial, bound, every, k)
		}
	}
}

func TestDrainStartsUpToCapacity(t *testing.T) {
	queue := []Item{q(1, P2, 0), q(2, P1, 1), q(3, P0, 2), q(4, P0, 3)}
	starts, rest, by := Drain(queue, 1, 3, 0, 1)
	if len(starts) != 2 || starts[0].ID != 3 || starts[0].FairShare || starts[1].ID != 1 || !starts[1].FairShare {
		t.Fatalf("starts %+v; want P0 #3 at the head, then P2 #1 as the fair-share start", starts)
	}
	if len(rest) != 2 || by != 0 {
		t.Fatalf("rest %+v bypasses %d", rest, by)
	}
	if len(queue) != 4 || queue[0].ID != 1 {
		t.Fatal("Drain modified its input")
	}
	if starts, _, _ := Drain(queue, 5, 5, 0, 1); len(starts) != 0 {
		t.Fatal("started work with no free slot")
	}
	if starts, rest, _ := Drain(queue, 9, 0, 0, 0); len(starts) != 4 || len(rest) != 0 || starts[0].ID != 3 || starts[3].ID != 1 {
		t.Fatalf("uncapped drain %+v", starts)
	}
}
