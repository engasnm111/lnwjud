import assert from 'node:assert/strict';

export async function verifyWorkbench({call, reject}) {
  await call('skills_list', {}, v => assert.ok(v.skills.some(s => s.name === 'demo')));
  await call('skill_match', {query:'Verify'}, v => assert.ok(v.matches.some(s => s.name === 'demo')));
  for (const name of ['skills_read', 'skill_load']) {
    await call(name, {skillId:'demo'}, v => {
      assert.match(v.content, /Demo skill/);
      assert.equal(v.autoExecuted, false);
    });
  }
  await call('skills_import', {sourcePath:'.agents/skills/demo/SKILL.md'}, v => assert.equal(v.imported, true));
  const plugin = {name:'demo-plugin'};
  await call('plugin_install', {source:'demo.plugin.json'}, v => assert.equal(v.enabled, false));
  await call('plugin_enable', plugin, v => assert.equal(v.enabled, true));
  await call('plugin_list', {}, v => assert.ok(v.plugins.some(p => p.name === plugin.name && p.enabled)));
  await call('plugin_disable', plugin, v => assert.equal(v.enabled, false));
  await call('plugin_remove', {...plugin, userConfirmed:true}, v => assert.equal(v.removed, true));

  await call('project_profile_set', {profile:{language:'typescript'}}, v => assert.equal(v.dryRun, true));
  await call('project_profile_set', {profile:{language:'typescript'}, dryRun:false}, v => assert.equal(v.executed, true));
  await call('project_profile_get', {}, v => assert.equal(v.profile.language, 'typescript'));
  await call('response_mode', {mode:'compact'}, v => assert.equal(v.mode, 'compact'));
  await call('tool_batch', {calls:[
    {id:'ok',tool:'read_file',arguments:{path:'src/model.ts'}},
    {id:'reject',tool:'write_file',arguments:{path:'overwritten',content:'never written'}},
    {id:'recursive',tool:'tool_batch'},
    {id:'cross',tool:'workspace_info',arguments:{workspaceId:'wrong'}},
  ]}, v => {
    assert.equal(v.compact, true);
    assert.match(v.results[0].result.content, /AuditMarker/);
    assert.equal(v.failed, 3);
    for (const item of v.results.slice(1)) assert.equal(item.error.code, 'PERMISSION_DENIED');
  });
  await call('recipe_list', {}, v => assert.ok(v.recipes.some(r => r.name === 'bugfix' && r.available)));
  await call('recipe_catalog', {}, v => assert.ok(v.recipes.some(r => r.inputSchemas.git_status)));
  await call('recipe_describe', {name:'code-review'}, v => assert.ok(v.steps.includes('git_diff')));
  await call('recipe_run', {name:'bugfix',dryRun:true}, v => assert.equal(v.executed,false));
  for(const name of ['code-review','bugfix','release-check','frontend-debug']){
    await call('recipe_run', {name,prompt:'AuditMarker'}, v => {
      assert.equal(v.status,'completed',JSON.stringify(v.execution.results.filter(r=>!r.ok)));
      assert.ok(v.executed && v.steps.length===v.execution.results.length);
    });
  }
  const hook = {name:'after-health'};
  await call('hook_register', {...hook,event:'afterTool',tool:'health'}, v => assert.equal(v.registered,true));
  await call('health', {}, v => assert.equal(v.status,'ok'));
  await call('hook_list', {}, v => assert.ok(v.hooks.some(item => item.name === hook.name &&
    item.matches.some(event => event.toolName === 'health' && event.phase === 'completed'))));
  await call('hook_remove', {...hook,userConfirmed:true}, v => assert.ok(v.removed));
  const schema = {id:'sample',version:'1.0.0',schema:{type:'object',properties:{note:{type:'string'}}}};
  await call('tool_schema_register', schema, v => assert.ok(v.registered));
  await reject('tool_schema_register', {...schema,id:'read_file'}, 'INVALID_INPUT');
  await call('tool_schema_list', {}, v => {
    assert.equal(v.registeredDataSchemas.sample.executable, false);
    assert.ok(!v.schemas.some(item=> item.id === schema.id));
  });
  const stats = await call('cache_stats', {}, v => assert.ok(v.bytes > 0 && v.entries > 0));
  await reject('cache_invalidate', {expectedGeneration:'different'}, 'CONFLICT');
  if(stats) await call('cache_invalidate', {expectedGeneration:stats.generation}, v => assert.ok(v.cleared));
  await call('cache_stats', {}, v => assert.equal(v.indexed,false));
  await call('workspace_index', {}, v => assert.ok(v.entries.length));
  await call('cache_clear', {userConfirmed:true}, v => assert.ok(v.cleared));
  await call('workspace_index', {}, v => assert.ok(v.entries.length));
}
