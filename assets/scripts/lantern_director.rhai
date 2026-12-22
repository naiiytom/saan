// Directs "Lanterns of the Woven Shrine": encounters, relighting, the Gloom Warden, dialogue and mood.
// Difficulty and mood depend only on how many lanterns are lit, so they can be lit in any order.

const WAKE_SECONDS = 0.6;
const LIGHT_SECONDS = 2.0;
const RESPAWN_SECONDS = 1.6;

fn lanterns() { ["lantern_pond", "lantern_grove", "lantern_stairs"] }

// Where each lantern's Stalkers appear, relative to the lantern.
fn ambush(name) {
    switch name {
        "lantern_pond" => [vec3(3.5, 0.0, -3.0), vec3(-3.0, 0.0, -3.5), vec3(2.5, 0.0, 4.0), vec3(-2.5, 0.0, 4.5)],
        "lantern_grove" => [vec3(-3.5, 0.0, -3.0), vec3(3.2, 0.0, -3.5), vec3(-2.5, 0.0, 4.0), vec3(3.0, 0.0, 4.5)],
        _ => [vec3(4.0, 0.0, 1.0), vec3(6.5, 0.0, -0.5), vec3(-2.8, 0.0, 0.5), vec3(8.5, 0.0, 0.8)]
    }
}

fn lit_names() {
    let lit = [];
    for name in lanterns() { if is_lit(find(name)) { lit.push(name); } }
    lit
}

fn weave_foe(pattern, at) {
    burst(at + vec3(0.0, 0.8, 0.0), 0.5, 0.25, 0.8, 16);
    weave(pattern, at)
}

fn weave_encounter(name, lit) {
    let centre = pos_of(find(name));
    let spots = ambush(name);
    let stalkers = if lit == 2 { 4 } else { 3 };
    for i in 0..stalkers { weave_foe("shadow_stalker", centre + spots[i]); }
    let moths = [0, 2, 3][lit];
    let perches = [vec3(-3.8, 1.2, -1.0), vec3(3.8, 1.2, -1.0), vec3(0.0, 1.2, 4.2)];
    for i in 0..moths { weave_foe("gloom_moth", centre + perches[i]); }
    sound("synth/gloom");
    shake(0.08);
}

fn weave_warden() {
    sound("synth/gloom");
    shake(0.3);
    weave_foe("gloom_warden", vec3(0.0, 2.4, -11.6))
}

fn settle_mood(lit) { mood(["dusk", "night1", "night2", "deep_night"][lit], 4.0); }

// Counts how long H has been held near `spot`, showing the prompt. Returns the new count.
fn hold(held, spot, reach, text, seconds, dt) {
    let near = (pos_of(hero()) - spot).flat_length() < reach;
    if !near || input_held() { clear_prompt(); return 0.0; }
    held = if interact_held() && can_act(hero()) { held + dt } else { 0.0 };
    prompt(text, held / seconds);
    held
}

fn begin(s) {
    s.phase = "explore";
    s.held = 0.0;
    s.down = 0.0;
    s.hurt_at = 1.0;
    s.lantern = "";
    s.cracked = false;
    lit_count(0, 3);
    objective("Find a dead lantern");
    say_and_wait("Shrine-keeper", "You came with the last of the light, traveller. The lanterns of the Woven Shrine are dead, and the gloom is gathering.");
    say_and_wait("Shrine-keeper", "Three lanterns: one on the pond, one in the bamboo, one above the stairs. Take them in any order you like.");
    say_and_wait("Shrine-keeper", "Hold H beside a lantern to wake it. The shadows will object. Strike with J, dash with K, throw a spirit orb with L.");
    s
}

// The hero wakes at the last lit lantern. Lit lanterns stay lit; only the current encounter starts over.
fn respawn(s) {
    despawn_enemies();
    let at = vec3(0.0, 0.0, 9.8);
    if s.last_lit != () { at = pos_of(find(s.last_lit)) + vec3(0.0, 0.0, 1.2); }
    place(hero(), at);
    revive(hero());
    burst(at + vec3(0.0, 0.8, 0.0), 1.0, 0.75, 0.35, 20);
    sound("synth/chime");
    s.down = 0.0;
    s.hurt_at = 1.0;
    if s.phase == "warden" {
        s.moths = false;
        s.warden = weave_warden();
    } else {
        s.phase = "explore";
        track("explore");
        objective("Find a dead lantern");
    }
    s
}

fn lantern_lit(s) {
    let lantern = find(s.lantern);
    light_lantern(lantern);
    // The flame restores the hero, so the next fight starts fair.
    revive(hero());
    burst(pos_of(lantern) + vec3(0.0, 1.5, 0.0), 1.0, 0.7, 0.3, 40);
    sound("synth/chime");
    clear_prompt();
    s.last_lit = s.lantern;
    let lit = lit_names().len();
    lit_count(lit, 3);
    settle_mood(lit);
    if lit == 1 {
        say("Shrine-keeper", "The first flame holds! Stay near its light when they crowd you. Shadows wade through it like deep water.", 6.0);
        say("Shrine-keeper", "But every flame draws bolder things. Watch the air.", 4.0);
    }
    if lit < 3 {
        s.phase = "explore";
        track("explore");
        objective("Find a dead lantern");
    } else {
        s.phase = "warden";
        s.moths = false;
        s.warden = weave_warden();
        track("finale");
        objective("Lure the Gloom Warden into lantern light");
        say("Shrine-keeper", "All three burn. Now the Warden wakes, on the shrine steps!", 4.5);
        say("Shrine-keeper", "Steel passes through it in the dark. Lead it into the light of a lantern, and strike there.", 6.0);
    }
    s
}

fn on_tick(ctx) {
    let s = ctx.state;
    if s.phase == () { s = begin(s); }

    if !is_alive(hero()) && s.phase != "dawn" && s.phase != "done" {
        clear_prompt();
        s.held = 0.0;
        s.down += ctx.dt;
        if s.down >= global::RESPAWN_SECONDS { s = respawn(s); }
        ctx.state = s;
        return ctx;
    }

    // Damage breaks a hold.
    let now = health(hero());
    if now < s.hurt_at { s.held = 0.0; }
    s.hurt_at = now;

    switch s.phase {
        "explore" => {
            let closest = "";
            for name in lanterns() {
                if !is_lit(find(name)) && (pos_of(hero()) - pos_of(find(name))).flat_length() < 2.0 { closest = name; }
            }
            if closest == "" {
                clear_prompt();
                s.held = 0.0;
            } else {
                s.held = hold(s.held, pos_of(find(closest)), 2.0, "Hold [H] to wake the lantern", global::WAKE_SECONDS, ctx.dt);
                if s.held >= global::WAKE_SECONDS {
                    s.held = 0.0;
                    s.lantern = closest;
                    s.phase = "fight";
                    clear_prompt();
                    track("combat");
                    objective("Drive back the gloom");
                    weave_encounter(closest, lit_names().len());
                }
            }
        }
        "fight" => {
            if enemies_alive() == 0 {
                s.phase = "clear";
                track("explore");
                objective("Relight the " + s.lantern.sub_string(8) + " lantern");
            }
        }
        "clear" => {
            s.held = hold(s.held, pos_of(find(s.lantern)), 2.0, "Hold [H] to light the lantern", global::LIGHT_SECONDS, ctx.dt);
            if s.held >= global::LIGHT_SECONDS { s.held = 0.0; s = lantern_lit(s); }
        }
        "warden" => {
            if !is_alive(s.warden) {
                despawn_enemies();
                clear_boss();
                shake(0.35);
                burst(vec3(0.0, 4.0, -13.0), 1.0, 0.8, 0.5, 40);
                s.phase = "shrine";
                track("explore");
                objective("Relight the shrine");
            } else if !s.moths && health(s.warden) <= 0.5 {
                s.moths = true;
                let at = pos_of(s.warden);
                weave_foe("gloom_moth", at + vec3(-3.0, 1.2, 0.0));
                weave_foe("gloom_moth", at + vec3(3.0, 1.2, 0.0));
                shake(0.4);
                if !s.cracked {
                    s.cracked = true;
                    let shrine = find("moon_shrine");
                    crack(shrine, vec3(-1.9, 3.4, 1.4), 0.7);
                    crack(shrine, vec3(1.2, 4.2, 1.2), 0.8);
                    crack(shrine, vec3(2.3, 2.2, 1.6), 0.5);
                    sound("synth/collapse");
                }
            }
        }
        "shrine" => {
            s.held = hold(s.held, vec3(0.0, 2.4, -12.0), 2.4, "Hold [H] to relight the shrine", global::LIGHT_SECONDS, ctx.dt);
            if s.held >= global::LIGHT_SECONDS {
                light_lantern(find("moon_shrine"));
                burst(vec3(0.0, 5.0, -12.0), 1.0, 0.75, 0.35, 60);
                sound("synth/chime");
                clear_prompt();
                objective("");
                track("dawn");
                mood("dawn", 7.0);
                say_and_wait("Shrine-keeper", "Look east. I had forgotten the colour of it.");
                say_and_wait("Shrine-keeper", "Thread by thread, you wove the light back in. The shrine will remember your hands.");
                say_and_wait("Shrine-keeper", "Rest here a while, traveller. The night can wait its turn.");
                s.phase = "dawn";
            }
        }
        "dawn" => {
            if !talking() { finish(); s.phase = "done"; }
        }
    }
    ctx.state = s;
    ctx
}
