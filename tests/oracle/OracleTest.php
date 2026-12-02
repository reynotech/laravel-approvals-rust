<?php
declare(strict_types=1);

namespace ReynoTECH\Approvals\Tests\Feature;

// Generates tests/oracle/php.json: the diffs and md5 the PHP package makes for the scenarios of tests/oracle.rs.
// Run from a checkout of reynotech/laravel-approvals:
//   ORACLE_OUT=/path/to/tests/oracle/php.json vendor/bin/phpunit --bootstrap tests/bootstrap.php OracleTest.php

use Illuminate\Database\Eloquent\Model;
use ReynoTECH\Approvals\Concerns\RequiresApprovalWhenChanges;
use ReynoTECH\Approvals\Contracts\Approvable;
use ReynoTECH\Approvals\Contracts\GatesCreation;
use ReynoTECH\Approvals\Models\Modification;
use ReynoTECH\Approvals\Tests\Fixtures\CastedApprovableModel;
use ReynoTECH\Approvals\Tests\Fixtures\ApprovableModel;
use ReynoTECH\Approvals\Tests\TestCase;

class OracleCreation extends Model implements Approvable, GatesCreation
{
    use RequiresApprovalWhenChanges;
    protected $table = 'regression_models';
    protected $guarded = ['id'];
    protected $casts = ['payload' => 'array'];
    public function requiresApprovalOnCreate(array $attributes): bool { return true; }
    public function approvalCreationMode(): string { return GatesCreation::DEFERRED; }
}

final class OracleTest extends TestCase
{
    private array $out = [];

    private function dump(string $name, ?Modification $m): void
    {
        $this->out[$name] = $m ? ['modifications_json' => json_encode($m->modifications), 'raw_column' => \Illuminate\Support\Facades\DB::table('modifications')->where('id', $m->id)->value('modifications'), 'md5' => $m->md5, 'flow' => $m->flow, 'status' => $m->status, 'is_update' => $m->is_update, 'approvers_required' => $m->approvers_required, 'meta' => $m->meta] : null;
    }

    public function test_dump(): void
    {
        // plain scalar
        $a = ApprovableModel::create(['name' => 'Acme', 'status' => 'draft']);
        $a->gateChanges = true;
        $a->name = 'Acme Inc';
        $a->save();
        $this->dump('scalar_update', $a->getLastModification());

        // array cast: null -> list; list append; map edit; map remove; clear
        $cases = [
            'array_null_to_map' => [null, ['a' => 1]],
            'array_map_edit' => [['a' => 1, 'b' => 2], ['a' => 9, 'b' => 2]],
            'array_map_remove' => [['a' => 1, 'b' => 2], ['a' => 1]],
            'array_list_append' => [['a', 'b'], ['a', 'b', 'c']],
            'array_empty_it' => [['a', 'b'], []],
            'array_clear_null' => [['a' => 1], null],
            'array_slash_unicode' => [null, ['u' => 'http://x/y', 'n' => 'ñandú']],
            // Keys in the order a MySQL json column returns them: shorter first.
            'array_floats' => [null, ['a' => 10.0, 'bb' => 1.0e25, 'ccc' => 1.5e-7, 'dddd' => 0.1]],
            'array_dotted_keys' => [['a.b' => 1, 'kept' => 1], ['a.b' => 2, 'kept' => 1]],
        ];
        foreach ($cases as $name => [$from, $to]) {
            $m = ApprovableModel::create(['name' => $name, 'rules' => $from]);
            $m->gateChanges = true;
            $m->rules = $to;
            $m->save();
            $this->dump($name, $m->getLastModification());
        }

        // schemaless
        $schemaless = [
            'schemaless_add_key' => [['a' => 1], ['a' => 1, 'b' => 2]],
            'schemaless_edit' => [['a' => 1, 'b' => 2], ['a' => 9, 'b' => 2]],
            'schemaless_remove' => [['a' => 1, 'b' => 2], ['a' => 1]],
            'schemaless_null_to_map' => [null, ['a' => 1]],
            'schemaless_nested' => [['x' => ['p' => 1, 'q' => 2]], ['x' => ['p' => 1, 'q' => 9]]],
        ];
        foreach ($schemaless as $name => [$from, $to]) {
            $c = CastedApprovableModel::create(['extra' => $from]);
            $c->gateChanges = true;
            $c->extra = $to;
            $c->save();
            $this->dump($name, $c->getLastModification());
        }

        // direct audit row of an array change (not forApproval)
        $d = ApprovableModel::create(['name' => 'D', 'rules' => ['a' => 1]]);
        $d->rules = ['a' => 2];
        $d->save();
        $this->dump('audit_array', $d->getLastModification());

        // forced empty request
        $f = ApprovableModel::create(['name' => 'F']);
        $f->gateChanges = true;
        $f->forceModification()->save();
        $this->dump('forced_empty', $f->getLastModification());

        // full save
        $g = ApprovableModel::create(['name' => 'G', 'notes' => null]);
        $g->gateChanges = true;
        $g->withFullSaveModification();
        $g->name = 'G2';
        $g->save();
        $this->dump('full_save', $g->getLastModification());

        // creation deferred (null attribute, array attribute, string)
        $c = new OracleCreation(['name' => 'N', 'status' => 'x', 'notes' => null, 'payload' => ['k' => 'v']]);
        $c->save();
        $this->dump('creation_deferred', $c->getLastModification());

        file_put_contents(getenv('ORACLE_OUT'), json_encode($this->out, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES | JSON_UNESCAPED_UNICODE));
        $this->assertTrue(true);
    }
}
