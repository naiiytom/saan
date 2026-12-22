// Shadow Stalker: routes around obstacles to the hero, winds up, then strikes.

const REACH = 1.5;
const WIND_UP = 0.45;

fn on_tick(ctx) {
    let s = ctx.state;
    if s.rest == () { s.rest = 0.6; s.wind_up = 0.0; }
    s.rest = max(s.rest - ctx.dt, 0.0);

    let away = ctx.target_pos - ctx.pos;
    let distance = away.flat_length();
    if !can_act(ctx.me) {
        s.wind_up = 0.0;
        tint(ctx.me, 1.0, 1.0, 1.0);
    } else if s.wind_up > 0.0 {
        // A visible tell before the strike, so it can be dodged.
        ctx.walk(away, 0.0);
        s.wind_up -= ctx.dt;
        tint(ctx.me, 1.0, 0.45, 0.45);
        if s.wind_up <= 0.0 {
            tint(ctx.me, 1.0, 1.0, 1.0);
            attack(ctx.me, ctx.target_pos);
            s.rest = 1.1;
        }
    } else if distance < REACH {
        ctx.walk(away, 0.0);
        if s.rest <= 0.0 && is_alive(hero()) { s.wind_up = WIND_UP; }
    } else if distance < 26.0 {
        ctx.walk(steer(ctx.pos, ctx.target_pos), 3.1 * ground_speed(ctx.me));
    } else {
        ctx.walk(away, 0.0);
    }
    ctx.state = s;
    ctx
}
