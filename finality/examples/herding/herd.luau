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

    -- A witness can raise vigilance without revealing an unseen predator.
    -- Re-reading the same report never extends its original deadline.
    if alarm then
        state.alertUntil = math.max(state.alertUntil or 0, alarm.tick + profile.alertTicks)
    end
    if observations.threat then
        state.alertUntil = now + profile.alertTicks
        return "flee", {away = observations.threat, min_cost = 3}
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

return Herd
