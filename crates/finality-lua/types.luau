--!strict
-- Luau type definitions for Horizon's `finality-lua` scripting runtime.
-- Drop this file into your mod's workspace and point Luau LSP at it for autocomplete.

export type GoalFlag = "move" | "look" | "jump" | "target"

export type RaycastHit = {
    block: vector,
    position: vector,
    normal: vector,
    distance: number,
}

export type NearbyEntity = {
    id: number,
    social_id: string?,
    velocity: vector,
    kind: string,
    position: vector,
    distance: number,
    hostile: boolean,
}

export type PlayerInfo = {
    id: number,
    name: string,
    uuid: string,
    position: vector,
    yaw: number,
    pitch: number,
    dimension: string,
    game_mode: number,
    held: { item: string }?,
    effects: { string },
    armor: { string },
}

export type Mob = {
    id: number,
    kind: string,
    position: vector,
    yaw: number,
    pitch: number,
    baby: boolean,
    in_water: boolean,
    navigation_done: boolean,
    nearest_player: PlayerInfo?,
    data: { [string]: any },
    block: (self: Mob, x: number, y: number, z: number) -> string?,
    surface_height: (self: Mob, x: number, z: number) -> number?,
    nearby: (self: Mob, range: number?) -> { NearbyEntity },
    nearest: (self: Mob, kind: string, range: number?) -> NearbyEntity?,
    -- raycast_blocks, has_line_of_sight and can_see share one budget of 32 rays per
    -- goal callback; a 33rd ray raises an error rather than returning false.
    raycast_blocks: (self: Mob, target: vector) -> RaycastHit?,
    has_line_of_sight: (self: Mob, target: vector) -> boolean,
    jump: (self: Mob) -> (),
    look_at: (self: Mob, target: vector) -> (),
    navigate_to: (self: Mob, target: vector, speed: number) -> boolean,
    move_to: (self: Mob, target: vector, speed: number) -> boolean,
    stop_navigation: (self: Mob) -> (),
    delta_movement: (self: Mob) -> vector,
    set_delta_movement: (self: Mob, velocity: vector) -> boolean,
    add_delta_movement: (self: Mob, delta: vector) -> boolean,
}

export type PositionPreferences = {
    min_cost: number?,
    direction: vector?,
    toward: vector?,
    away: vector?,
}

export type CoverCandidate = {
    position: vector,
    cost: number,
    distance: number,
    progress: number,
    cover: boolean,
    visible: boolean,
    unknown: boolean,
}

export type ReachableArea = {
    count: number,
    truncated: boolean,
    contains: (self: ReachableArea, position: vector) -> boolean,
    cost: (self: ReachableArea, position: vector) -> number?,
    positions: (self: ReachableArea) -> { vector },
    best: (self: ReachableArea, options: PositionPreferences?) -> vector?,
    choose_weighted: (self: ReachableArea, draw: number, options: PositionPreferences?) -> vector?,
    cover: (self: ReachableArea) -> { CoverCandidate }?,
}

export type ReachableAreaOptions = {
    cover_from: vector?,
    cover_limit: number?,
}

export type GroupNeighbors = {
    members: { NearbyEntity },
    count: number,
    center: vector?,
    velocity: vector?,
    spread: number?,
}

-- Optional bounded claim about a remembered subject. `subject` is where the
-- observer believes the water or danger is; the signal's own `position` stays
-- the caller's. Hops are capped at 3 and `observed` may be at most 600 ticks
-- old. A relay keeps `origin`, `incident`, `subject`, `observed` and cannot
-- exceed the origin's `confidence`; `hops` is 0 exactly when the sender is the
-- origin. Violations raise; a refused relay returns false from emit_signal.
export type SignalReportOptions = {
    subject: vector,
    observed: number, -- original observation tick (integer, <= horizon.game_time())
    incident: string, -- 1..96 bytes, unique per origin
    origin: string?, -- social_id of the first observer; omit when it is the sender
    confidence: number?, -- 0..1, default 1
    hops: number?, -- 0..3, default 0
}

export type SignalReport = {
    subject: vector,
    observed: number,
    age: number, -- game ticks since `observed`
    origin: string,
    incident: string,
    confidence: number,
    hops: number,
    relayed: boolean, -- hops > 0: a rumor, not the sender's own sighting
}

export type SignalOptions = {
    group: string?,
    radius: number?,
    duration: number?,
    strength: number?,
    report: SignalReportOptions?,
}

export type SocialSignal = {
    kind: string,
    source: string,
    position: vector,
    distance: number,
    strength: number,
    tick: number,
    report: SignalReport?,
}

export type HeardEvent = {
    kind: string,
    tick: number,
    position: vector,
    strength: number,
    muffled: boolean,
}

export type GoalMob = Mob & {
    -- Authoritative server pose at callback entry, not interpolated client
    -- rendering. Nil if the goal backend does not provide a pose.
    head_yaw: number?,
    head_pitch: number?,
    body_yaw: number?,
    eye_position: vector,
    can_see: (self: GoalMob, point: vector, range: number?, fov: number?) -> boolean,
    heard: (self: GoalMob, kind: string?, sensitivity: number?) -> { HeardEvent },
    dimension: string?,
    social_id: (self: GoalMob) -> string,
    group: (self: GoalMob, slot: string) -> string?,
    set_group: (self: GoalMob, slot: string, id: string?) -> (),
    group_neighbors: (self: GoalMob, slot: string, range: number?) -> GroupNeighbors?,
    emit_signal: (self: GoalMob, kind: string, options: SignalOptions) -> boolean,
    signals: (self: GoalMob, kind: string?) -> { SocialSignal },
    reachable_area: (self: GoalMob, max_cost: number, options: ReachableAreaOptions?) -> ReachableArea?,
}

export type GoalDef = {
    name: string,
    flags: { GoalFlag }?,
    can_use: ((self: any, mob: GoalMob) -> boolean)?,
    can_continue: ((self: any, mob: GoalMob) -> boolean)?,
    start: ((self: any, mob: GoalMob) -> ())?,
    tick: ((self: any, mob: GoalMob) -> ())?,
    stop: ((self: any, mob: GoalMob) -> ())?,
    every: (self: any, timer_name: string, interval_ticks: number) -> boolean,
}

export type EntityBuilder = {
    kind: string,
    goals: (self: EntityBuilder, defs: { { any } }) -> (),
    on_spawned: (self: EntityBuilder, cb: (ev: { kind: string, position: vector, x: number, y: number, z: number, natural: boolean }) -> ()) -> (),
    on_tick: (self: EntityBuilder, cb: (mob: Mob) -> ()) -> (),
    on_hurt: (self: EntityBuilder, cb: (mob: Mob, hit: { causing: number }) -> ()) -> (),
    on_interact: (self: EntityBuilder, cb: (mob: Mob, player: PlayerInfo?, held: { item: string? }) -> boolean?) -> (),
    on_death: (self: EntityBuilder, cb: (mob: Mob, cause: { causing: number }) -> ()) -> (),
}

export type ModHandle = {
    id: string,
    entity: (self: ModHandle, kind: string) -> EntityBuilder,
    command: (self: ModHandle, spec: string, perm_level: number, handler: (player: PlayerInfo?, args: { [string]: any }) -> ()) -> (),
}

export type Modkit = {
    mod: (mod_id: string) -> ModHandle,
    Goal: (def: GoalDef) -> GoalDef,
    tell: (who: string, text: string) -> (),
}

export type PanelAction = {
    panel_id: string,
    widget_id: string,
    kind: string,
    value: any?,
    command: string?,
}

export type PanelSpec = {
    id: string,
    title: string,
    open: boolean?,
    docked: ("top_left" | "top_right" | "bottom_left" | "bottom_right")?,
    closable: boolean?,
    default_pos: { number }?,
    default_size: { number }?,
    min_size: { number }?,
    elements: { { [string]: any } },
}

export type PanelApi = {
    set: (spec: PanelSpec) -> (),
    open: (id: string) -> (),
    close: (id: string) -> (),
    toggle: (id: string) -> (),
    remove: (id: string) -> (),
    on_action: (panel_id: string, cb: (action: PanelAction) -> ()) -> (),
}

export type HorizonApi = {
    on: (event_name: string, cb: (...any) -> (), filter: string?) -> (),
    game_time: () -> number,
    ticks: () -> number,
    after: (ticks: number, cb: () -> ()) -> (),
    block: (x: number, y: number, z: number) -> string?,
    surface_height: (x: number, z: number) -> number?,
    players: () -> { PlayerInfo },
    raycast: (player_key: string, range: number) -> RaycastHit?,
    raycast_blocks: (from: vector, to: vector) -> RaycastHit?,
    has_line_of_sight: (from: vector, to: vector) -> boolean,
    action_bar: (who: string, text: string) -> (),
    title: (who: string, slot: string, text: string) -> (),
    summon: (dimension: string, kind: string, pos: vector) -> (),
    give_items: (player: string, item_id: string, count: number) -> (),
    run_command: (cmd: string) -> (),
    feedback: (text: string) -> (),
    panel: PanelApi,
    inspect_entity: (id: number, label: string?) -> (),
    log: (text: string) -> (),
}

declare modkit: Modkit
declare horizon: HorizonApi
