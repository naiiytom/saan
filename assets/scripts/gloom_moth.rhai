// Gloom Moth: drifts above the hero's height, keeps its distance and spits slow orbs.

const TELL = 0.5;

fn on_tick(ctx) {
    let s = ctx.state;
    if s.wait == () {
        // Moths woven together must not shoot in step.
        s.wait = 1.4 + abs(ctx.pos.x * 0.7 % 1.3);
        s.clock = abs(ctx.pos.z);
    }
    s.clock += ctx.dt;

    let height = max(ctx.target_pos.y + 1.1, height_at(ctx.pos) + 0.5) + sin(s.clock * 2.4) * 0.18;
    ctx.set_pos(ctx.pos.x, ctx.pos.y + (height - ctx.pos.y) * min(ctx.dt * 3.0, 1.0), ctx.pos.z);

    if !can_act(ctx.me) {
        tint(ctx.me, 1.0, 1.0, 1.0);
        ctx.state = s;
        return ctx;
    }

    let away = ctx.target_pos - ctx.pos;
    let distance = away.flat_length();
    let ahead = vec3(away.x, 0.0, away.z).normalize();
    let around = vec3(-ahead.z, 0.0, ahead.x);
    let heading = if distance > 6.0 { ahead } else if distance < 4.5 { ahead * -1.0 } else { around * 0.6 };
    // Never drift into walls or over ground the hero could not strike it on.
    let limit = ctx.target_pos.y + 1.3;
    if height_at(ctx.pos + heading * 0.8) > limit { heading = ahead; }
    if height_at(ctx.pos + heading * 0.8) > limit && height_at(ctx.pos) <= limit { heading = around; }
    if height_at(ctx.pos + heading * 0.8) > limit && height_at(ctx.pos) <= limit { heading = around * -1.0; }
    ctx.walk(heading, 2.4 * ground_speed(ctx.me));

    s.wait -= ctx.dt;
    if s.wait <= 0.0 && is_alive(hero()) {
        let aim = ctx.target_pos + vec3(0.0, 0.9, 0.0) - ctx.pos;
        shoot(ctx.me, ctx.pos + vec3(0.0, 0.4, 0.0), aim.normalize() * 5.0, 10.0);
        s.wait = 2.4;
    }
    if s.wait < TELL { tint(ctx.me, 1.0, 0.5, 0.5); } else { tint(ctx.me, 1.0, 1.0, 1.0); }
    ctx.state = s;
    ctx
}
