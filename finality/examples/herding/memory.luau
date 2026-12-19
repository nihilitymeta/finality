-- Per-animal stimulus memory. This is a decision helper, not a world query.
-- Store the returned state in mob.data; all saved positions are plain numbers.
-- Hearing produces disturbances (never an inferred attacker identity), sight
-- produces firsthand sightings, and social signals produce secondhand reports.
-- A report is either a bare alarm (the position is the caller's) or a bounded
-- report with its own subject position. Reports never become a threat.
local Memory = {}

local DEFAULTS = {
    capacity = 8,
    halfLife = 40,
    expireBelow = 0.05,
    recoveryTicks = 120,
    habituationStep = 0.25,
    minNovelty = 0.1,
    coarse = 4,
    alertThreshold = 0.2,
    threatThreshold = 0.1,
    interestThreshold = 0.05,
    -- Collective reports. maxHops and reportMaxAge mirror the engine's caps
    -- (3 and 600): the engine refuses anything beyond them.
    maxHops = 3,
    reportMaxAge = 600,
    hopDecay = 0.7,
    shareThreshold = 0.2,
    conflictDistance = 16,
}

local CHANNELS = {
    hearing = "disturbance",
    sight = "sighting",
    report = "report",
    pain = "pain",
}

local function setting(state, key)
    local config = state.config
    local value = if config then config[key] else nil
    if value == nil then return DEFAULTS[key] end
    return value
end

local function finite(value)
    return type(value) == "number" and value == value
        and value ~= math.huge and value ~= -math.huge
end

local function point(value)
    if type(value) ~= "table" and type(value) ~= "vector" then return nil end
    local x, y, z = value.x or value[1], value.y or value[2], value.z or value[3]
    if not (finite(x) and finite(y) and finite(z)) then return nil end
    return x, y, z
end

local function confidence(state, record, now)
    local half_life = math.max(1, setting(state, "halfLife"))
    local age = math.max(0, now - (record.tick or now))
    return (record.strength or 0) * 2 ^ (-age / half_life)
end

local function salience(state, record, now)
    return confidence(state, record, now) * (record.novelty or 1)
end

function Memory.new(options)
    local config = {}
    for key, value in pairs(DEFAULTS) do config[key] = value end
    if options then
        for key, value in pairs(options) do
            if DEFAULTS[key] ~= nil then config[key] = value end
        end
    end
    return {version = 1, records = {}, config = config}
end

-- Remove faded records and, when full, the least salient one. Ties evict the
-- older observation. This is called lazily; no per-tick world scan is needed.
function Memory.prune(state, now)
    if type(state) ~= "table" or type(state.records) ~= "table" then return end
    now = if finite(now) then now else 0
    local expire_below = math.max(0, setting(state, "expireBelow"))
    for index = #state.records, 1, -1 do
        local record = state.records[index]
        if type(record) ~= "table" or not finite(record.tick)
            or confidence(state, record, now) < expire_below then
            table.remove(state.records, index)
        end
    end

    local capacity = math.max(0, math.floor(setting(state, "capacity")))
    while #state.records > capacity do
        local weakest, weakest_score, weakest_tick = 1, math.huge, math.huge
        for index, record in ipairs(state.records) do
            local score = salience(state, record, now)
            local tick = record.tick or 0
            if score < weakest_score or (score == weakest_score and tick < weakest_tick) then
                weakest, weakest_score, weakest_tick = index, score, tick
            end
        end
        table.remove(state.records, weakest)
    end
end

-- Add or coalesce one observation. Returns the record, whether its key is new,
-- and a status: "new", "incident", "coalesced", "duplicate", "stale" or
-- "invalid". Only "new" and "incident" represent a fresh event.
-- A caller must not put an inferred identity on hearing: source is deliberately
-- ignored for that sense. For sight/report it must be a stable social ID.
function Memory.observe(state, now, observation)
    if type(state) ~= "table" or type(observation) ~= "table" then
        return nil, false, "invalid"
    end
    now = if finite(now) then now else 0
    state.records = state.records or {}
    Memory.prune(state, now)

    local sense = tostring(observation.sense or "")
    local channel = CHANNELS[sense]
    local kind = tostring(observation.kind or "")
    local x, y, z = point(observation.position)
    local tick = observation.tick
    if not channel or kind == "" or not x or not finite(tick) then
        return nil, false, "invalid"
    end

    local strength = observation.strength
    if strength == nil then strength = 1 end
    if not finite(strength) or strength <= 0 then
        return nil, false, "invalid"
    end
    strength = math.min(1, strength)

    local dimension = tostring(observation.dimension or "unknown")
    local source
    if sense ~= "hearing" and observation.source ~= nil then
        source = tostring(observation.source)
    end
    -- A bounded report names its origin and incident; those, not the relaying
    -- animal, identify it, so every path to one incident coalesces.
    local origin, incident, hops
    if sense == "report" and observation.incident ~= nil then
        origin = if observation.origin ~= nil then tostring(observation.origin) else ""
        incident = tostring(observation.incident)
        hops = observation.hops
        if hops == nil then hops = 0 end
        if origin == "" or incident == "" or not finite(hops) or hops < 0
            or hops ~= math.floor(hops) then
            return nil, false, "invalid"
        end
        source = origin
    end
    local coarse = math.max(1, setting(state, "coarse"))
    local cell = string.format(
        "%d:%d:%d",
        math.floor(x / coarse),
        math.floor(y / coarse),
        math.floor(z / coarse)
    )
    -- Stable social identity when known, otherwise a deliberately coarse place.
    local identity = if incident then "rep:" .. origin .. ":" .. incident
        elseif source then "id:" .. source else "at:" .. cell
    local key = table.concat({dimension, sense, kind, identity}, "|")
    -- heard() has no event ID. Coalesce same-tick events at the same memory key;
    -- an optional caller-provided ID can distinguish genuinely different events.
    local event = if observation.id ~= nil
        then "id:" .. tostring(observation.id)
        else "tick:" .. tostring(tick) .. ":" .. key

    local direct = sense ~= "report"
    local provenance = if sense == "hearing" then "heard"
        elseif direct then "witnessed"
        elseif hops == 0 then "reported" -- the sender saw it itself
        elseif hops then "rumor" -- relayed at least once
        else "reported"
    local danger = observation.danger == true or sense == "pain"
    local harm = observation.pain == true or sense == "pain"

    local record
    for _, candidate in ipairs(state.records) do
        if candidate.key == key then
            record = candidate
            break
        end
    end

    if record then
        -- Snapshots are re-readable. Never let an old event refresh the memory.
        if tick < (record.tick or tick) then
            return record, false, "stale"
        end
        -- A closer copy of the same report is better evidence of who saw it,
        -- but it never moves the original tick, so it cannot extend the memory.
        local function closer()
            if hops and hops < (record.hops or math.huge) then
                record.hops = hops
                record.provenance = provenance
                record.reported = observation.reported
            end
        end
        if event == record.event then
            if tick == record.tick then
                record.strength = math.max(record.strength or 0, strength)
                record.danger = record.danger or danger
                record.harm = record.harm or harm
                closer()
            end
            return record, false, "duplicate"
        end
        if tick == record.tick then
            -- Same-tick events at one key are coalesced, not extra exposures.
            record.strength = math.max(record.strength or 0, strength)
            record.danger = record.danger or danger
            record.harm = record.harm or harm
            closer()
            return record, false, "coalesced"
        end

        local elapsed = math.max(0, tick - (record.tick or tick))
        local recovery = math.max(1, setting(state, "recoveryTicks"))
        local novelty = math.min(1, (record.novelty or 1) + elapsed / recovery)
        if danger or harm then
            novelty = 1
        else
            novelty = math.max(setting(state, "minNovelty"),
                novelty - setting(state, "habituationStep"))
        end
        record.x, record.y, record.z = x, y, z
        record.tick = tick
        record.strength = strength
        record.novelty = novelty
        record.exposures = (record.exposures or 1) + 1
        record.event = event
        record.danger = record.danger or danger
        record.harm = record.harm or harm
        closer()
        Memory.prune(state, now)
        return record, false, "incident"
    end

    record = {
        key = key,
        sense = sense,
        channel = channel,
        kind = kind,
        dimension = dimension,
        source = source,
        x = x,
        y = y,
        z = z,
        tick = tick,
        first_tick = tick,
        strength = strength,
        novelty = 1,
        exposures = 1,
        event = event,
        direct = direct,
        danger = danger,
        harm = harm,
        provenance = provenance,
        origin = origin,
        incident = incident,
        hops = hops,
        reported = if incident then observation.reported else nil,
    }
    table.insert(state.records, record)
    Memory.prune(state, now)
    return record, true, "new"
end

-- Remember a bounded report from `mob:signals()`. Only the report's own
-- subject is used: the call's position belongs to the caller and is ignored.
-- Reception strength only gates audibility (`options.min_strength`, default
-- 0.1, returns "faint"): how loud a call was says nothing about where the
-- subject is. Belief is the sender's confidence discounted once per hop, and
-- the memory ages from the ORIGINAL observation tick, so a loop or a slow
-- relay cannot make news look fresher than it is.
-- `options.dimension` is the receiver's `mob.dimension`.
function Memory.observe_report(state, now, call, options)
    if type(state) ~= "table" or type(call) ~= "table"
        or type(call.report) ~= "table" then
        return nil, false, "invalid"
    end
    local report = call.report
    local hops, confidence = report.hops, report.confidence
    if not (finite(hops) and finite(confidence) and finite(call.strength)
        and finite(report.observed)) or hops < 0 or hops > setting(state, "maxHops")
        or confidence <= 0 or call.strength <= 0 or report.observed > now
        or now - report.observed > setting(state, "reportMaxAge")
        or type(report.origin) ~= "string" or type(report.incident) ~= "string" then
        return nil, false, "invalid"
    end
    local gate = options and options.min_strength
    if gate == nil then gate = 0.1 end
    if call.strength < gate then return nil, false, "faint" end
    local strength = math.min(1, confidence) * setting(state, "hopDecay") ^ hops
    return Memory.observe(state, now, {
        sense = "report", kind = call.kind, tick = report.observed,
        position = report.subject, dimension = options and options.dimension,
        strength = strength, origin = report.origin, incident = report.incident,
        hops = hops, reported = math.min(1, confidence),
    })
end

-- Build the `report` option for `mob:emit_signal` from a recalled or stored
-- record: a firsthand record is shared as this animal's own (hops 0), a report
-- is relayed one hop further with its origin, incident, subject, original tick
-- and confidence unchanged. Returns nil and a reason when it should not be
-- shared: "faded", "old", "hops", "own" (it came back to its origin),
-- "unattributed" (a bare alarm has no subject to relay) or "future" (the record
-- is newer than `now`: on the first tick after a world load `horizon.ticks()`
-- can still read 0, and the engine would refuse such a report).
-- `options.origin` is this animal's `mob:social_id()`.
function Memory.report_for(state, now, record, options)
    options = options or {}
    local own = options.origin
    if type(own) ~= "string" or own == "" then return nil, "origin" end
    if type(record) ~= "table" or not (finite(record.x) and finite(record.y)
        and finite(record.z) and finite(record.tick)) then
        return nil, "invalid"
    end
    if record.tick > now then return nil, "future" end
    if now - record.tick > setting(state, "reportMaxAge") then return nil, "old" end
    local threshold = options.min_confidence
    if threshold == nil then threshold = setting(state, "shareThreshold") end
    if confidence(state, record, now) < threshold then return nil, "faded" end

    local report = {
        subject = vector.create(record.x, record.y, record.z),
        observed = record.tick,
    }
    if record.direct then
        local coarse = math.max(1, setting(state, "coarse"))
        report.origin = own
        report.hops = 0
        report.confidence = math.min(1, record.strength or 0)
        report.incident = string.sub(string.format("%s:%d:%d:%d:%d", record.kind,
            record.tick, math.floor(record.x / coarse), math.floor(record.y / coarse),
            math.floor(record.z / coarse)), 1, 96)
    else
        if not (record.origin and record.incident and record.hops and record.reported) then
            return nil, "unattributed"
        end
        if record.origin == own then return nil, "own" end
        if record.hops + 1 > setting(state, "maxHops") then return nil, "hops" end
        report.origin = record.origin
        report.incident = record.incident
        report.hops = record.hops + 1
        report.confidence = record.reported
    end
    return report
end

-- Drop records matching a recall-style filter (dimension, sense, channel, kind,
-- source, direct) and return how many were removed. An animal that leaves a
-- herd keeps what it saw itself; call this with {channel = "report"} to also
-- discard what the herd told it.
function Memory.forget(state, filter)
    if type(state) ~= "table" or type(state.records) ~= "table" then return 0 end
    filter = filter or {}
    local removed = 0
    for index = #state.records, 1, -1 do
        local record = state.records[index]
        if (filter.dimension == nil or record.dimension == filter.dimension)
            and (filter.sense == nil or record.sense == filter.sense)
            and (filter.channel == nil or record.channel == filter.channel)
            and (filter.kind == nil or record.kind == filter.kind)
            and (filter.source == nil or record.source == filter.source)
            and (filter.direct == nil or record.direct == filter.direct) then
            table.remove(state.records, index)
            removed += 1
        end
    end
    return removed
end

-- Fresh reports of one kind that disagree about where the subject is. They are
-- never merged: each pair is returned as {a, b, distance} for the mod to weigh
-- by provenance, hops and confidence. `filter.distance` overrides the setting.
function Memory.conflicts(state, now, filter)
    filter = filter or {}
    local limit = filter.distance
    if limit == nil then limit = setting(state, "conflictDistance") end
    local reports = Memory.recall(state, now, {
        dimension = filter.dimension, kind = filter.kind, channel = "report",
        min_confidence = filter.min_confidence,
    })
    local pairs_ = {}
    for i = 1, #reports do
        for j = i + 1, #reports do
            local a, b = reports[i], reports[j]
            if a.kind == b.kind and a.incident ~= nil and b.incident ~= nil then
                local distance = vector.magnitude(a.position - b.position)
                if distance > limit then
                    table.insert(pairs_, {a = a, b = b, distance = distance})
                end
            end
        end
    end
    return pairs_
end

-- Return fresh record copies with lazy confidence/salience and vector positions.
-- Filters: dimension, sense, channel, kind, source, direct, danger, min_confidence,
-- min_salience. The saved state itself never receives a vector.
function Memory.recall(state, now, filter)
    if type(state) ~= "table" then return {} end
    now = if finite(now) then now else 0
    filter = filter or {}
    Memory.prune(state, now)
    local result = {}
    for _, record in ipairs(state.records or {}) do
        local conf = confidence(state, record, now)
        local sal = conf * (record.novelty or 1)
        local matches = (filter.dimension == nil or record.dimension == filter.dimension)
            and (filter.sense == nil or record.sense == filter.sense)
            and (filter.channel == nil or record.channel == filter.channel)
            and (filter.kind == nil or record.kind == filter.kind)
            and (filter.source == nil or record.source == filter.source)
            and (filter.direct == nil or record.direct == filter.direct)
            and (filter.danger == nil or record.danger == filter.danger)
            and (filter.min_confidence == nil or conf >= filter.min_confidence)
            and (filter.min_salience == nil or sal >= filter.min_salience)
        if matches then
            local copy = {}
            for key, value in pairs(record) do copy[key] = value end
            copy.age = math.max(0, now - record.tick)
            copy.confidence = conf
            copy.salience = sal
            copy.position = vector.create(record.x, record.y, record.z)
            table.insert(result, copy)
        end
    end
    table.sort(result, function(a, b)
        if a.salience ~= b.salience then return a.salience > b.salience end
        if a.confidence ~= b.confidence then return a.confidence > b.confidence end
        if a.tick ~= b.tick then return a.tick > b.tick end
        return a.key < b.key
    end)
    return result
end

-- Map memory to the herd helper's inputs. Only direct sight/pain can supply
-- `threat`; a report's position is its caller's position, never the danger's.
function Memory.assess(state, now, filter)
    filter = filter or {}
    local records = Memory.recall(state, now, filter)
    local assessment = {records = records}
    local alert_threshold = filter.alert_threshold
    if alert_threshold == nil then alert_threshold = setting(state, "alertThreshold") end
    local threat_threshold = filter.threat_threshold
    if threat_threshold == nil then threat_threshold = setting(state, "threatThreshold") end
    local interest_threshold = filter.interest_threshold
    if interest_threshold == nil then interest_threshold = setting(state, "interestThreshold") end

    for _, record in ipairs(records) do
        if not assessment.interest and record.channel == "disturbance"
            and record.salience >= interest_threshold then
            assessment.interest = record.position
            assessment.interest_tick = record.tick
        end
        if not assessment.threat and record.direct and record.danger
            and (record.channel == "sighting" or record.channel == "pain")
            and record.salience >= threat_threshold then
            assessment.threat = record.position
            assessment.threat_tick = record.tick
            assessment.threat_record = record
        end
    end

    -- The strongest bounded report: where someone else says the subject is.
    -- It is a rumor to weigh, never a threat or a confirmed position.
    for _, record in ipairs(records) do
        if record.channel == "report" and record.incident ~= nil
            and record.salience >= alert_threshold then
            assessment.reported = {
                position = record.position, tick = record.tick, kind = record.kind,
                origin = record.origin, incident = record.incident, hops = record.hops,
                provenance = record.provenance, confidence = record.confidence,
            }
            break
        end
    end

    local strongest = records[1]
    if strongest and strongest.salience >= alert_threshold then
        assessment.alert = {
            key = strongest.key,
            tick = strongest.tick,
            sense = strongest.sense,
            channel = strongest.channel,
            kind = strongest.kind,
            confidence = strongest.confidence,
            salience = strongest.salience,
        }
    end
    return assessment
end

return Memory