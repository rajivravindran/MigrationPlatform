package batch_test

import (
	"testing"

	"github.com/stretchr/testify/require"

	"github.com/migration-platform/orchestrator/internal/batch"
)

func ref(k, v string) batch.DependencyRef { return batch.DependencyRef{Key: k, Version: v} }

// Two packages that each require what the other provides can never start:
// the admission of the second one must refuse the loop and name it.
func TestCrossPackageCycleIsFoundAndExplained(t *testing.T) {
	inFlight := batch.WorkNode{ID: "package wave-1/customers", Requires: []batch.DependencyRef{ref("orders", "1")}, Provides: []batch.DependencyRef{ref("customers", "1")}}
	incoming := batch.WorkNode{ID: "package wave-2/orders", Requires: []batch.DependencyRef{ref("customers", "1")}, Provides: []batch.DependencyRef{ref("orders", "1")}, New: true}

	c := batch.FindCrossPackageCycle([]batch.WorkNode{inFlight, incoming}, nil)
	require.NotNil(t, c)
	require.ElementsMatch(t, []string{"package wave-1/customers", "package wave-2/orders"}, c.Path)
	require.Contains(t, c.Error(), "package wave-2/orders requires customers@1, provided by package wave-1/customers")
	require.Contains(t, c.Error(), "package wave-1/customers requires orders@1, provided by package wave-2/orders")

	// A requirement already met by a qualified historical completion is not
	// an edge: the loop is broken.
	require.Nil(t, batch.FindCrossPackageCycle([]batch.WorkNode{inFlight, incoming}, func(r batch.DependencyRef) bool {
		return r == ref("customers", "1")
	}))
}

func TestCrossPackageCycleIgnoresLoopsThatDoNotInvolveTheNewPackage(t *testing.T) {
	a := batch.WorkNode{ID: "package a/x", Requires: []batch.DependencyRef{ref("y", "1")}, Provides: []batch.DependencyRef{ref("x", "1")}}
	b := batch.WorkNode{ID: "package b/y", Requires: []batch.DependencyRef{ref("x", "1")}, Provides: []batch.DependencyRef{ref("y", "1")}}
	fresh := batch.WorkNode{ID: "package c/z", Requires: []batch.DependencyRef{ref("x", "1")}, Provides: []batch.DependencyRef{ref("z", "1")}, New: true}
	// a and b already deadlock each other (their own admission problem); the
	// new package only waits on x and must not be refused for their loop.
	require.Nil(t, batch.FindCrossPackageCycle([]batch.WorkNode{a, b, fresh}, nil))

	// A three-package loop through the new package is found, across plans too.
	plan := batch.WorkNode{ID: "plan billing/accounts", Requires: []batch.DependencyRef{ref("z", "1")}, Provides: []batch.DependencyRef{ref("accounts", "1")}}
	pkg := batch.WorkNode{ID: "package d/q", Requires: []batch.DependencyRef{ref("accounts", "1")}, Provides: []batch.DependencyRef{ref("q", "1")}}
	incoming := batch.WorkNode{ID: "package e/z", Requires: []batch.DependencyRef{ref("q", "1")}, Provides: []batch.DependencyRef{ref("z", "1")}, New: true}
	c := batch.FindCrossPackageCycle([]batch.WorkNode{plan, pkg, incoming}, nil)
	require.NotNil(t, c)
	require.Len(t, c.Path, 3)
}

func TestCrossPackageVersionMismatchIsNotAnEdge(t *testing.T) {
	// Requiring customers@2 when only customers@1 is in flight is a wait on
	// something nobody provides, not a loop.
	other := batch.WorkNode{ID: "package wave-1/customers", Requires: []batch.DependencyRef{ref("orders", "1")}, Provides: []batch.DependencyRef{ref("customers", "1")}}
	incoming := batch.WorkNode{ID: "package wave-2/orders", Requires: []batch.DependencyRef{ref("customers", "2")}, Provides: []batch.DependencyRef{ref("orders", "1")}, New: true}
	require.Nil(t, batch.FindCrossPackageCycle([]batch.WorkNode{other, incoming}, nil))
}
