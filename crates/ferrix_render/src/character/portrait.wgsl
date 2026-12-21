// Included with skin.wgsl. TEXCOORD_0 maps the iris and follows the hair.
// TEXCOORD_1.x selects opaque, skin, cornea or hair.
struct Surface {
    @builtin(position) clip: vec4f,
    @location(0) normal: vec3f,
    @location(1) color: vec3f,
    @location(2) world: vec3f,
    @location(3) uv: vec2f,
    @location(4) @interpolate(flat) kind: u32,
}
@vertex fn portrait(@location(0) p: vec4f, @location(1) n: vec4f,
                    @location(2) c: vec4f, @location(3) attr: vec3f) -> Surface {
    return Surface(frame.camera*p, n.xyz, c.xyz, p.xyz, attr.xy, u32(attr.z));
}

fn eye(uv: vec2f, n: vec3f, view: vec3f, key: vec3f) -> vec3f {
    // Air to cornea to aqueous humor. Project onto the recessed iris plane.
    let dome = normalize(mix(n, vec3f(0.,0.,1.),.72) + vec3f(uv * 0.56,0));
    let outer = refract(-view,dome,1./1.376);
    let inner = refract(outer,normalize(n+dome),1.376/1.336);
    let q = uv + outer.xy * 0.07 + inner.xy * 0.22;
    let r = length(q);
    let theta = atan2(q.y,q.x);
    let strands = sin(theta*97.+sin(theta*16.)*3.+r*4.)*0.5 + sin(theta*153.+r)*0.35;
    let radius = frame.controls.x;
    let iris = mix(vec3f(.022,.22,.21),vec3f(.42,.23,.056),1.-smoothstep(radius,.82,r))
        * (1.+.25*strands) * (1.-.86*smoothstep(.77,1.,r));
    let pupil = mix(vec3f(.004,.008,.012),iris,smoothstep(radius-.025,radius+.025,r));
    let base = mix(pupil,vec3f(.88,.79,.695),smoothstep(.97,1.03,r));
    let fresnel = .024+.976*pow(1.-saturate(dot(dome,view)),5.);
    let reflected = reflect(-view,dome);
    let wet = pow(saturate(dot(reflected,key)),92.)*4. + pow(saturate(dot(reflected,normalize(vec3f(.65,.35,.78)))),240.);
    return base*(.74-.36*smoothstep(.12,.88,uv.y)) + fresnel*vec3f(.47,.7,1.) + wet;
}

@fragment fn shade(v: Surface) -> @location(0) vec4f {
    let n = normalize(v.normal);
    let view = normalize(vec3f(.27,1.31,4.06)-v.world);
    let key = normalize(vec3f(-.68,.64,.72));
    let h = normalize(view+key);
    let rim = pow(saturate(dot(n, normalize(vec3f(.84,.4,-.49)))),2.);
    let light = saturate(dot(n,key));
    let dx = dpdx(v.world);
    let dy = dpdy(v.world);
    let du = vec2f(dpdx(v.uv.x),dpdy(v.uv.x));
    if v.kind == 2u { return vec4f(eye(v.uv,n,view,key),0); }
    if v.kind == 3u {
        // Differentiate position along constant U to follow animated strands.
        let flow = dy*du.x-dx*du.y;
        let t = normalize(flow-n*dot(n,flow)+vec3f(0.,1e-11,0.));
        let shift = .09*sin(v.uv.x*65.+v.uv.y*8.);
        let a = dot(normalize(t+n*shift),h);
        let b = dot(normalize(t-n*.25),h);
        let strand = .86+.1*sin(v.uv.x*221.)+.07*sin(v.uv.x*519.+v.uv.y*5.);
        let sheen = vec3f(.38,.22,.12)*pow(saturate(1.-a*a),65.)
                  + vec3f(.29,.078,.021)*pow(saturate(1.-b*b),18.);
        return vec4f(strand*(v.color*(.26+light)+frame.controls.z*sheen*light+rim*vec3f(.52,.19,.065)),0);
    }
    if v.kind == 1u {
        let wrapped = saturate((dot(n,key)+.27)/1.27);
        let warm = vec3f(1.,.88,.81)*wrapped + vec3f(.27,.275,.326);
        let gloss = .11*pow(saturate(dot(n,h)),38.)+.038*pow(saturate(dot(n,h)),180.);
        // Store negative linear view depth only on skin. The resolve background has alpha 1.
        return vec4f(v.color*warm+gloss+rim*vec3f(.48,.22,.14),-1./v.clip.w);
    }
    return vec4f(v.color*(.26+.85*light)+vec3f(.1,.22,.3)*rim+.21*smoothstep(.09,.35,v.color.g)*pow(saturate(dot(n,h)),50.),0);
}
