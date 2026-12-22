// Gloom Warden: slow, heavy, and only touchable where lantern light reaches.

const REACH = 2.6;
const WIND_UP = 0.7;
const RING_EVERY = 6.0;

fn on_tick(ctx) {
    let s = ctx.state;
    if s.rest == () { s.rest = 1.2; s.wind_up = 0.0; s.ring = 4.0; }
    s.rest = max(s.rest - ctx.dt, 0.0);
    s.ring -= ctx.dt;

    let shielded = !in_lantern_light(ctx.pos);
    set_immune(ctx.me, shielded);
    boss("Gloom Warden", health(ctx.me), shielded);

    let away = ctx.target_pos - ctx.pos;
    let distance = away.flat_length();
    let hero_up = is_alive(hero());
    if shielded { tint(ctx.me, 0.6, 0.5, 0.9); } else { tint(ctx.me, 1.0, 1.0, 1.0); }

    if s.wind_up > 0.0 {
        // Hits do not break this wind-up: step out of the way instead.
        s.wind_up -= ctx.dt;
        tint(ctx.me, 1.0, 0.4, 0.4);
        if can_act(ctx.me) { ctx.walk(away, 0.0); }
        if s.wind_up <= 0.0 {
            attack(ctx.me, ctx.target_pos);
            shake(0.1);
            s.rest = 1.5;
        }
    } else if can_act(ctx.me) {
        if s.ring <= 0.0 && hero_up {
            for i in 0..8 {
                let angle = i.to_float() * 0.7853982;
                let out = vec3(cos(angle), 0.0, sin(angle));
                shoot(ctx.me, ctx.pos + out * 1.2 + vec3(0.0, 0.8, 0.0), out * 4.5, 12.0);
            }
            s.ring = RING_EVERY;
        }
        if distance < REACH {
            ctx.walk(away, 0.0);
            if s.rest <= 0.0 && hero_up { s.wind_up = WIND_UP; }
        } else {
            ctx.walk(steer(ctx.pos, ctx.target_pos), 2.5 * ground_speed(ctx.me));
        }
    } else {
        // Stay red until the blow has landed.
        tint(ctx.me, 1.0, 0.4, 0.4);
    }
    ctx.state = s;
    ctx
}
