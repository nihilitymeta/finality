-- Per-animal stimulus memory. This is a decision helper, not a world query.
-- Store the returned state in mob.data; all saved positions are plain numbers.
-- Hearing produces disturbances (never an inferred attacker identity), sight
-- produces firsthand sightings, and social signals produce secondhand reports.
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
    local coarse = math.max(1, setting(state, "coarse"))
    local cell = string.format(
        "%d:%d:%d",
        math.floor(x / coarse),
        math.floor(y / coarse),
        math.floor(z / coarse)
    )
    -- Stable social identity when known, otherwise a deliberately coarse place.
    local identity = if source then "id:" .. source else "at:" .. cell
    local key = table.concat({dimension, sense, kind, identity}, "|")
    -- heard() has no event ID. Coalesce same-tick events at the same memory key;
    -- an optional caller-provided ID can distinguish genuinely different events.
    local event = if observation.id ~= nil
        then "id:" .. tostring(observation.id)
        else "tick:" .. tostring(tick) .. ":" .. key

    local direct = sense ~= "report"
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
        if event == record.event then
            if tick == record.tick then
                record.strength = math.max(record.strength or 0, strength)
                record.danger = record.danger or danger
                record.harm = record.harm or harm
            end
            return record, false, "duplicate"
        end
        if tick == record.tick then
            -- Same-tick events at one key are coalesced, not extra exposures.
            record.strength = math.max(record.strength or 0, strength)
            record.danger = record.danger or danger
            record.harm = record.harm or harm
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
    }
    table.insert(state.records, record)
    Memory.prune(state, now)
    return record, true, "new"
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