package template

// Row ordering declared by a template (Execution.Rows).
const (
	RowsSequential  = "sequential"
	RowsIndependent = "independent"
)

const (
	// DefaultMaxParallelRows applies when a template declares independent
	// rows without a limit.
	DefaultMaxParallelRows = 4
	// MaxParallelRowsLimit bounds the in-flight rows of one job run so a
	// chunk's activity fan-out stays bounded.
	MaxParallelRowsLimit = 64
)

// Execution declares how rows of one job may be scheduled.
//
// Rows "sequential" (the default) processes one row at a time in source
// order. "independent" asserts that no row depends on the effect of another
// row, so up to MaxParallelRows rows of one ingested chunk may be in flight
// at once. Steps within a row always run in order.
type Execution struct {
	Rows            string `json:"rows,omitempty"`
	MaxParallelRows int    `json:"maxParallelRows,omitempty"`
}

// RowParallelism is how many rows may be in flight at once: 1 unless the
// template declares independent rows.
func (rt *RuleTemplate) RowParallelism() int {
	if rt.Execution == nil || rt.Execution.Rows != RowsIndependent {
		return 1
	}
	n := rt.Execution.MaxParallelRows
	if n <= 0 {
		n = DefaultMaxParallelRows
	}
	if n > MaxParallelRowsLimit {
		n = MaxParallelRowsLimit
	}
	return n
}

// Quota declares the request rate a destination account or contract allows
// across every worker of the deployment (architecture review A6). Requests
// of one organization that share a Key draw from one coordinated budget;
// without a Key the budget is keyed by destination host and auth secret.
// RequestsPerSecond and Burst default to the deployment's
// DESTINATION_QUOTA_DEFAULT_RPS / _BURST. When active jobs declare different
// rates for one key, the lowest applies.
type Quota struct {
	Key               string  `json:"key,omitempty"`
	RequestsPerSecond float64 `json:"requestsPerSecond,omitempty"`
	Burst             int     `json:"burst,omitempty"`
}
