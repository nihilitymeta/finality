-- Copy into a mod's scripts/ directory. Call from a goal when deciding
-- where to go. The caller supplies sensed companions, not all nearby mobs.
local Herd = {}

local function remember(point)
    return {x = point.x, y = point.y, z = point.z}
end

local function recall(point)
    return vector.create(point.x, point.y, point.z)
end

-- state belongs to one animal; keep it under mob.data. Observations use
-- world coordinates. Only first-hand alarms are eligible for propagation.
function Herd.decide(state, now, position, observations, profile)
    local center = vector.create(0, 0, 0)
    local heading = vector.create(0, 0, 0)
    local separation = vector.create(0, 0, 0)
    local weight = 0
    local alarm
    for _, peer in ipairs(observations.peers) do
        local offset = peer.position - position
        local distance = vector.magnitude(offset)
        if distance > 0 and distance < profile.spacing then
            separation -= offset / distance * (1 - distance / profile.spacing)
        end
        if peer.bond > 0 then
            center += offset * peer.bond
            weight += peer.bond
            if peer.heading then heading += peer.heading * peer.bond end
            if peer.alarm and peer.alarm.tick <= now
                and now - peer.alarm.tick < profile.alertTicks
                and (not alarm or peer.alarm.tick > alarm.tick) then
                alarm = peer.alarm
            end
        end
    end

    if weight > 0 then
        state.lastCenter = remember(position + center / weight)
        state.lastContact = now
    elseif state.lastContact and now - state.lastContact >= profile.memoryTicks then
        state.lastCenter, state.lastContact, state.returning = nil, nil, nil
    end

    -- A witness or a memory can raise vigilance without revealing an unseen
    -- predator. Deadlines come from the original observation tick, so reading
    -- the same snapshot again cannot keep the animal alert forever.
    local alert_signal = observations.alert
    if type(alert_signal) == "number" then
        alarm = alarm or {tick = alert_signal}
    elseif type(alert_signal) == "table" then
        local tick = alert_signal.tick or now
        if not alarm or tick > alarm.tick then alarm = {tick = tick} end
    end
    if alarm and alarm.tick <= now and now - alarm.tick < profile.alertTicks then
        state.alertUntil = math.max(state.alertUntil or 0, alarm.tick + profile.alertTicks)
    end

    -- A threat is normally a live, firsthand vector. A memory adapter may pass
    -- {position=..., tick=...}; its old tick must not refresh the alert deadline.
    local threat = observations.threat
    local threat_tick = now
    if type(threat) == "table" and threat.position then
        threat_tick = threat.tick or now
        threat = threat.position
    end
    if threat then
        if threat_tick <= now and now - threat_tick < profile.alertTicks then
            state.alertUntil = math.max(state.alertUntil or 0, threat_tick + profile.alertTicks)
        end
        return "flee", {away = threat, min_cost = 3}
    end
    local alert = now < (state.alertUntil or 0)
    local anchor = state.lastCenter and recall(state.lastCenter)
    if anchor then
        local gap = vector.magnitude(anchor - position)
        if gap <= profile.rejoin then
            state.returning = false
        elseif gap >= profile.leash or alert then
            state.returning = true
        end
        if state.returning then
            return "regroup", {toward = anchor, min_cost = 1}
        end
    end
    if alert then return "watch", nil end
    if vector.magnitude(separation) > 0.001 then
        return "space", {direction = separation, min_cost = 1}
    end
    if observations.interest then
        return "stray", {toward = observations.interest, min_cost = 1}
    end
    if vector.magnitude(heading) > 0.001 then
        return "follow", {direction = heading, min_cost = 2}
    end
    return "graze", {min_cost = 2}
end

-- Choose the cheapest confirmed cover candidate from a reachable area.
-- Returns the position and the full evidence record, or nil when no cover is
-- known. Unknown/unloaded cells are deliberately not treated as cover.
function Herd.cover_target(area)
    if not area then return nil end
    local best
    for _, candidate in ipairs(area:cover() or {}) do
        if candidate.cover and (not best or candidate.cost < best.cost) then
            best = candidate
        end
    end
    if best then return best.position, best end
    return nil
end

return Herd
