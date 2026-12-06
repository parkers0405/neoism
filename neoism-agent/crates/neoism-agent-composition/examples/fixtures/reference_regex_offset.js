const sticky = /./uy;
sticky.lastIndex = 1;
const hit = sticky.exec('🌻x');
return [hit === null ? null : [hit[0], hit.index], sticky.lastIndex];