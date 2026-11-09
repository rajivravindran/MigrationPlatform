package batch

import (
	"fmt"
	"sort"
	"strings"
)

// WorkNode is a unit of work that takes part in cross-package gating: a file
// of a package or a plan step, with the dependency keys it requires and
// provides. Nodes of the package being admitted are marked New; the others
// are in-flight work in the same campaign and environment.
type WorkNode struct {
	// ID is unique across nodes, e.g. "package wave-2/orders" or "plan billing/accounts".
	ID       string
	Requires []DependencyRef
	Provides []DependencyRef
	New      bool
}

// CrossPackageCycle is a dependency loop that spans packages (or plans):
// every node waits, directly or through others, for itself. Path lists the
// nodes in order; Edges explains each hop.
type CrossPackageCycle struct {
	Path  []string
	Edges []string
}

func (c *CrossPackageCycle) Error() string {
	return "cross-package dependency cycle: " + strings.Join(c.Edges, "; ") + ". Nothing in this loop can ever start; change the manifests so one side no longer requires the other"
}

// FindCrossPackageCycle reports a dependency loop through at least one New
// node. An edge runs from a provider node to every node that requires what
// it provides, unless satisfied reports the requirement already met by a
// qualified historical completion (then nothing waits on it). Requirements
// nobody provides are not edges: they make a node wait, not loop.
func FindCrossPackageCycle(nodes []WorkNode, satisfied func(DependencyRef) bool) *CrossPackageCycle {
	providers := map[DependencyRef][]string{}
	for _, n := range nodes {
		for _, p := range n.Provides {
			providers[p] = append(providers[p], n.ID)
		}
	}
	type hop struct {
		to  string
		ref DependencyRef
	}
	// children[provider] = nodes waiting on it.
	children := map[string][]hop{}
	ids := make([]string, 0, len(nodes))
	isNew := map[string]bool{}
	for _, n := range nodes {
		ids = append(ids, n.ID)
		isNew[n.ID] = n.New
		for _, r := range n.Requires {
			if satisfied != nil && satisfied(r) {
				continue
			}
			for _, p := range providers[r] {
				if p == n.ID {
					continue // a file providing what it requires is caught by the in-package check
				}
				children[p] = append(children[p], hop{to: n.ID, ref: r})
			}
		}
	}
	for _, c := range children {
		sort.SliceStable(c, func(i, j int) bool { return c[i].to < c[j].to })
	}
	sort.Strings(ids)

	const (
		white = 0
		grey  = 1
		black = 2
	)
	colour := map[string]int{}
	var stack []string
	var stackHops []DependencyRef
	var found *CrossPackageCycle
	var visit func(id string) bool
	visit = func(id string) bool {
		colour[id] = grey
		stack = append(stack, id)
		for _, h := range children[id] {
			switch colour[h.to] {
			case white:
				stackHops = append(stackHops, h.ref)
				if visit(h.to) {
					return true
				}
				stackHops = stackHops[:len(stackHops)-1]
			case grey:
				// Close the loop: stack[k..] + back to h.to.
				k := 0
				for stack[k] != h.to {
					k++
				}
				path := append([]string(nil), stack[k:]...)
				hops := append([]DependencyRef(nil), stackHops[k:]...)
				hops = append(hops, h.ref)
				involvesNew := false
				for _, p := range path {
					if isNew[p] {
						involvesNew = true
					}
				}
				if !involvesNew {
					continue
				}
				edges := make([]string, 0, len(path))
				for i := range path {
					next := path[(i+1)%len(path)]
					edges = append(edges, fmt.Sprintf("%s requires %s, provided by %s", next, hops[i], path[i]))
				}
				found = &CrossPackageCycle{Path: path, Edges: edges}
				return true
			}
		}
		stack = stack[:len(stack)-1]
		colour[id] = black
		return false
	}
	for _, id := range ids {
		if colour[id] == white && visit(id) {
			return found
		}
	}
	return nil
}
