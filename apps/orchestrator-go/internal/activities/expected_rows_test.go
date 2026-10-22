package activities

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/migration-platform/orchestrator/internal/connectors"
)

type fakeSource struct {
	rows    int64
	failAt  int64
	opened  int
	slowFor time.Duration
}

func (f *fakeSource) Kind() string { return "csv" }

func (f *fakeSource) Open(_ context.Context, off connectors.Offset) (connectors.RowIterator, error) {
	f.opened++
	return &fakeIter{src: f, next: off.Items}, nil
}

type fakeIter struct {
	src  *fakeSource
	next int64
}

func (it *fakeIter) Next(ctx context.Context) (connectors.Row, connectors.Offset, bool, error) {
	if it.src.slowFor > 0 {
		select {
		case <-ctx.Done():
			return connectors.Row{}, connectors.Offset{}, false, ctx.Err()
		case <-time.After(it.src.slowFor):
		}
	}
	if it.src.failAt > 0 && it.next == it.src.failAt {
		return connectors.Row{}, connectors.Offset{}, false, errors.New("read error")
	}
	if it.next >= it.src.rows {
		return connectors.Row{}, connectors.Offset{Items: it.next}, false, nil
	}
	it.next++
	return connectors.Row{Index: it.next - 1}, connectors.Offset{Items: it.next}, true, nil
}

func (it *fakeIter) Close() error { return nil }

func TestCountRowsReadsToTheEnd(t *testing.T) {
	src := &fakeSource{rows: 2500}
	beats := 0
	n, ok := countRows(context.Background(), src, time.Second, 10_000, func(int64) { beats++ })
	if !ok || n != 2500 {
		t.Fatalf("count = %d, %v; want 2500, true", n, ok)
	}
	if beats != 3 {
		t.Fatalf("heartbeats = %d, want one per 1000 rows (3)", beats)
	}
}

func TestCountRowsGivesUpRatherThanGuessing(t *testing.T) {
	if _, ok := countRows(context.Background(), &fakeSource{rows: 50}, time.Second, 10, nil); ok {
		t.Fatal("a source above the row cap must stay unknown")
	}
	if _, ok := countRows(context.Background(), &fakeSource{rows: 50, failAt: 20}, time.Second, 100, nil); ok {
		t.Fatal("a read error must leave the count unknown")
	}
	slow := &fakeSource{rows: 1000, slowFor: 5 * time.Millisecond}
	if _, ok := countRows(context.Background(), slow, 30*time.Millisecond, 100_000, nil); ok {
		t.Fatal("exceeding the time budget must leave the count unknown")
	}
}

func TestEmptySourceCountsZero(t *testing.T) {
	n, ok := countRows(context.Background(), &fakeSource{}, time.Second, 10, nil)
	if !ok || n != 0 {
		t.Fatalf("count = %d, %v; want 0, true", n, ok)
	}
}
