package quota

import "github.com/go-redis/redis/v9"

// Both scripts read the clock with Redis TIME so every worker agrees on
// "now" regardless of host clock skew. Times are microseconds. Numbers are
// written with string.format because Lua's tostring keeps only 14
// significant digits, which would truncate microsecond timestamps.
//
// Bucket hash fields:
//
//	tokens, ts            shared token bucket and its last refill time
//	rate, rate_until      effective configured rate and how long it holds
//	burst, burst_until    effective configured burst and how long it holds
//	factor, factor_ts     multiplicative backoff applied after 429s (0..1]
//	dec_ts                last time a 429 reduced factor
//	blocked_until         Retry-After: no grants before this time
//
// A lower declared rate/burst replaces the stored one immediately and holds
// for `hold`; a higher one replaces it only after the lower declaration has
// not been refreshed for `hold`. So the most conservative active
// declaration for a key wins.

const luaPrelude = `
local function num(v, d) local n = tonumber(v) if n == nil then return d end return n end
local function f6(v) return string.format('%.6f', v) end
local function f0(v) return string.format('%.0f', v) end
local t = redis.call('TIME')
local now = tonumber(t[1]) * 1000000 + tonumber(t[2])
`

// acquireScript tries to take one token.
//
// KEYS[1] bucket hash, KEYS[2] active-jobs sorted set, KEYS[3] this job's
// fair-share hash. ARGV: rate, burst, job id, ttl ms, hold us, active
// window us, factor recovery per second.
//
// Fairness: each job active within the window gets a sub-bucket refilled at
// rate/n. A job may take a shared token when its sub-bucket has one, or
// when the shared bucket holds spare tokens (at least half the burst and at
// least 2) — so capacity no other job is contending for is not wasted.
//
// Returns {granted 0|1, wait us, active jobs, effective rate * 1000}.
var acquireScript = redis.NewScript(luaPrelude + `
local rate = tonumber(ARGV[1])
local burst = tonumber(ARGV[2])
local job = ARGV[3]
local ttl = tonumber(ARGV[4])
local hold = tonumber(ARGV[5])
local window = tonumber(ARGV[6])
local recover = tonumber(ARGV[7])

local h = redis.call('HMGET', KEYS[1], 'tokens', 'ts', 'rate', 'rate_until', 'burst', 'burst_until', 'factor', 'factor_ts', 'blocked_until')
local cfg_rate, rate_until = num(h[3], nil), num(h[4], nil)
if cfg_rate == nil or rate_until == nil or now > rate_until or rate <= cfg_rate then
  cfg_rate = rate
  rate_until = now + hold
end
local cfg_burst, burst_until = num(h[5], nil), num(h[6], nil)
if cfg_burst == nil or burst_until == nil or now > burst_until or burst <= cfg_burst then
  cfg_burst = burst
  burst_until = now + hold
end

local factor = num(h[7], 1)
local factor_ts = num(h[8], now)
if factor < 1 and now > factor_ts then
  factor = math.min(1, factor + recover * (now - factor_ts) / 1000000)
end
factor_ts = now
local eff_rate = cfg_rate * factor
local eff_burst = math.max(1, cfg_burst * factor)

local tokens, ts = num(h[1], nil), num(h[2], nil)
if tokens == nil or ts == nil then
  tokens = eff_burst
  ts = now
end
if now > ts then
  tokens = tokens + (now - ts) / 1000000 * eff_rate
end
tokens = math.min(eff_burst, tokens)
ts = now
local blocked = num(h[9], 0)

redis.call('ZADD', KEYS[2], now, job)
redis.call('ZREMRANGEBYSCORE', KEYS[2], '-inf', now - window)
local n = redis.call('ZCARD', KEYS[2])
if n < 1 then n = 1 end
local job_rate = eff_rate / n
local job_burst = math.max(1, eff_burst / n)
local jh = redis.call('HMGET', KEYS[3], 'tokens', 'ts')
local jt, jts = num(jh[1], nil), num(jh[2], nil)
if jt == nil or jts == nil then
  jt = job_burst
  jts = now
end
if now > jts then
  jt = jt + (now - jts) / 1000000 * job_rate
end
jt = math.min(job_burst, jt)
jts = now

local granted = 0
local wait = 0
if blocked > now then
  wait = blocked - now
else
  local spare = tokens >= math.max(2, eff_burst / 2)
  if tokens >= 1 and (jt >= 1 or spare) then
    granted = 1
    tokens = tokens - 1
    jt = math.max(0, jt - 1)
  else
    if tokens < 1 then
      wait = (1 - tokens) / eff_rate * 1000000
    end
    if jt < 1 and not spare then
      local jw = (1 - jt) / job_rate * 1000000
      if jw > wait then wait = jw end
    end
  end
end

redis.call('HSET', KEYS[1], 'tokens', f6(tokens), 'ts', f0(ts), 'rate', f6(cfg_rate), 'rate_until', f0(rate_until),
  'burst', f6(cfg_burst), 'burst_until', f0(burst_until), 'factor', f6(factor), 'factor_ts', f0(factor_ts))
redis.call('HSET', KEYS[3], 'tokens', f6(jt), 'ts', f0(jts))
redis.call('PEXPIRE', KEYS[1], ttl)
redis.call('PEXPIRE', KEYS[2], ttl)
redis.call('PEXPIRE', KEYS[3], ttl)
return {granted, math.ceil(wait), n, math.floor(eff_rate * 1000)}
`)

// penalizeScript records a throttling response (429) for the bucket: no
// grants until now + retry-after, the shared bucket is emptied, and the rate
// factor is multiplied by `decrease` (at most once per `guard`, so many
// workers seeing the same burst of 429s back off once, not N times).
//
// KEYS[1] bucket hash. ARGV: retry-after us, decrease, min factor, ttl ms,
// guard us, factor recovery per second.
//
// Returns {factor * 1000, blocked for us}.
var penalizeScript = redis.NewScript(luaPrelude + `
local retry_after = tonumber(ARGV[1])
local decrease = tonumber(ARGV[2])
local minf = tonumber(ARGV[3])
local ttl = tonumber(ARGV[4])
local guard = tonumber(ARGV[5])
local recover = tonumber(ARGV[6])

local h = redis.call('HMGET', KEYS[1], 'factor', 'factor_ts', 'blocked_until', 'dec_ts')
local factor = num(h[1], 1)
local factor_ts = num(h[2], now)
if factor < 1 and now > factor_ts then
  factor = math.min(1, factor + recover * (now - factor_ts) / 1000000)
end
local dec_ts = num(h[4], nil)
if dec_ts == nil or now - dec_ts >= guard then
  factor = math.max(minf, factor * decrease)
  dec_ts = now
end
local blocked = math.max(num(h[3], 0), now + retry_after)
redis.call('HSET', KEYS[1], 'factor', f6(factor), 'factor_ts', f0(now), 'dec_ts', f0(dec_ts),
  'blocked_until', f0(blocked), 'tokens', f6(0), 'ts', f0(now))
redis.call('PEXPIRE', KEYS[1], ttl)
return {math.floor(factor * 1000), math.ceil(blocked - now)}
`)
