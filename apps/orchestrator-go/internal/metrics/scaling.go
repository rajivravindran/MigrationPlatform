package metrics

import "github.com/prometheus/client_golang/prometheus"

// Throughput and destination-admission metrics (P5). Labels are bounded
// enumerations; job, row, organization and destination identities are never
// labels (docs/observability.md).
var (
	// RowsCommitted counts row outcomes durably written to job_rows, once per
	// processing attempt (an activity redelivery of the same attempt is not
	// counted again). rate(rows_committed_total{status="succeeded"}) is the
	// committed useful-row throughput.
	RowsCommitted = prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "rows_committed_total",
		Help: "Row outcomes committed to job_rows, by status (succeeded, failed, unresolved).",
	}, []string{"status"})

	// DestinationRequests counts HTTP requests actually issued to a
	// destination: API attempts, including retries, lookups and throttled
	// responses. Compare with rows_committed_total for efficiency.
	DestinationRequests = prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "destination_requests_total",
		Help: "HTTP requests issued to destinations, by kind (send, lookup) and result class (2xx, 3xx, 4xx, 429, 5xx, transport).",
	}, []string{"kind", "class"})

	// QuotaWait observes how long each destination request waited for
	// admission (0 when a token was available).
	QuotaWait = prometheus.NewHistogramVec(prometheus.HistogramOpts{
		Name:    "destination_quota_wait_seconds",
		Help:    "Time a destination request waited for quota, by admission path (coordinated, fallback, local).",
		Buckets: prometheus.ExponentialBuckets(0.001, 2, 17),
	}, []string{"path"})

	QuotaThrottled = prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "destination_quota_throttled_total",
		Help: "Destination requests that had to wait for quota, by admission path.",
	}, []string{"path"})

	QuotaWaitExceeded = prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "destination_quota_wait_exceeded_total",
		Help: "Destination requests that gave up waiting for quota (nothing sent; the activity retries), by admission path.",
	}, []string{"path"})

	QuotaBackoffs = prometheus.NewCounter(prometheus.CounterOpts{
		Name: "destination_quota_backoffs_total",
		Help: "Throttling responses (429) that blocked a destination quota for Retry-After and reduced its shared rate.",
	})

	QuotaRedisErrors = prometheus.NewCounter(prometheus.CounterOpts{
		Name: "destination_quota_redis_errors_total",
		Help: "Coordinated quota operations that failed against Redis (admission fell back to the per-process limit).",
	})

	QuotaDegraded = prometheus.NewGauge(prometheus.GaugeOpts{
		Name: "destination_quota_degraded",
		Help: "1 while this worker admits destination requests with the per-process fallback because Redis is unavailable.",
	})
)

// Row chunk metrics (DEF-012). A chunk is one ProcessRowChunk activity;
// every worker that executes chunks exports these, so per-pod scraping shows
// how one job's work spreads across workers.
var (
	ChunkActivities = prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "row_chunks_total",
		Help: "ProcessRowChunk activities finished on this worker, by outcome (completed, stopped, failed).",
	}, []string{"outcome"})

	ChunkRows = prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "row_chunk_rows_total",
		Help: "Rows settled by ProcessRowChunk on this worker, by how (processed; resumed = settled by an earlier attempt).",
	}, []string{"how"})

	// BusinessKeyLookups counts parent references read from the
	// business-key map (ADR 0009), by how they were read: batch (once per
	// chunk or ingest batch) or reread (a miss of the template's own entity).
	BusinessKeyLookups = prometheus.NewCounterVec(prometheus.CounterOpts{
		Name: "business_key_lookups_total",
		Help: "Parent references read from the business-key map, by how (batch, reread).",
	}, []string{"how"})

	ChunkRowsInFlight = prometheus.NewGauge(prometheus.GaugeOpts{
		Name: "row_chunk_rows_in_flight",
		Help: "Rows this worker is processing inside chunk activities.",
	})
)

func init() {
	prometheus.MustRegister(RowsCommitted, DestinationRequests, QuotaWait, QuotaThrottled,
		QuotaWaitExceeded, QuotaBackoffs, QuotaRedisErrors, QuotaDegraded,
		ChunkActivities, ChunkRows, ChunkRowsInFlight, BusinessKeyLookups)
}

// StatusClass maps an HTTP status to a low-cardinality class label.
func StatusClass(status int) string {
	switch {
	case status == 429:
		return "429"
	case status >= 200 && status < 300:
		return "2xx"
	case status >= 300 && status < 400:
		return "3xx"
	case status >= 400 && status < 500:
		return "4xx"
	case status >= 500 && status < 600:
		return "5xx"
	}
	return "transport"
}
